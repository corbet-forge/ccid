use super::*;
use std::process::Command;

fn environment() -> Environment {
    let mut env: Environment = std::env::vars_os().collect();
    for name in [
        "CI_COMMIT_SHA",
        "CI",
        "ACT",
        "GITHUB_ACTIONS",
        "FORGEJO_ACTIONS",
        "GITEA_ACTIONS",
        "CCID_RESULT_CACHE",
        "CCID_CHANNEL_FILE",
        "CI_REPOSITORY_URL",
        "CC",
        "CXX",
        "CI_LINKER",
        "RUSTC_WRAPPER",
        "CCID_SKIPS",
    ] {
        env.remove(OsStr::new(name));
    }
    env
}

fn git(root: &Path, args: &[&str]) {
    assert!(Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=CI",
            "-c",
            "user.email=ci@example.invalid",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
        .status
        .success());
}

fn git_text(root: &Path, args: &[&str]) -> String {
    String::from_utf8(
        Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

fn fixture(name: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    fs::create_dir_all(path.join("src")).unwrap();
    fs::create_dir_all(path.join(".ci")).unwrap();
    fs::write(
        path.join("Cargo.toml"),
        "[package]\nname='verdict-fixture'\nversion='0.0.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::write(
        path.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"verdict-fixture\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    fs::write(path.join("src/lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
    fs::write(path.join(".gitignore"), ".ccid/\ntarget/\n.moon/\n").unwrap();
    fs::write(
        path.join(".ci/ccid.toml"),
        format!(
            "schema = 1\nproject = '{name}'\n[checks.verify]\nkind = 'commands'\ncommands = [['sh', '-c', 'echo ran >> .ccid/counter']]\ncache_tools = [['sh', '--version']]\n"
        ),
    )
    .unwrap();
    git(path, &["init", "--quiet"]);
    git(path, &["add", "."]);
    git(path, &["commit", "--quiet", "-m", "fixture"]);
    receipt(path, "verify", &[]);
    root
}

/// The receipt of a successful run of `check` that skipped these tests.
fn receipt(root: &Path, check: &str, skipped: &[&str]) {
    let results = root.join(".ccid/results");
    fs::create_dir_all(&results).unwrap();
    let event =
        json!({"event":"check-success","check":check,"skips":{"known":true,"skipped":skipped}});
    fs::write(results.join(format!("{check}.jsonl")), format!("{event}\n")).unwrap();
}

fn check() -> crate::Check {
    crate::Check {
        kind: "commands".into(),
        commands: vec![vec!["sh".into(), "-c".into(), "true".into()]],
        cache_tools: vec![vec!["sh".into(), "--version".into()]],
        ..Default::default()
    }
}

/// A channel file naming one binary digest.
fn channel(path: &Path, sha256: &str) {
    fs::write(
        path,
        serde_json::to_vec(&json!({
            "default": {"revision": "a".repeat(40), "sha256": sha256},
            "classes": {"heavy": {"revision": "a".repeat(40), "sha256": sha256}}
        }))
        .unwrap(),
    )
    .unwrap();
}

/// A channel file that names THIS binary as it is: the digest and the revision it carries (a CI or
/// release build embeds its commit, a local one reports `unversioned` and gets a stand-in).
fn channel_of_this_binary(path: &Path) {
    let tool = own_tool().unwrap();
    let revision = if is_hex(&tool.source_revision, 40) {
        tool.source_revision.clone()
    } else {
        "a".repeat(40)
    };
    fs::write(
        path,
        serde_json::to_vec(&json!({
            "default": {"revision": revision, "sha256": tool.sha256},
            "classes": {}
        }))
        .unwrap(),
    )
    .unwrap();
}

fn prepared(root: &Path, env: &Environment, name: &str) -> Prepared {
    let commit = commit(root, None, env).unwrap();
    prepare(root, name, &check(), env, &commit, &[]).unwrap()
}

#[test]
fn every_key_component_changes_the_key_and_none_is_provenance() {
    let fixture = fixture("key");
    let root = fixture.path();
    let mut env = environment();
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/key".into(),
    );
    let base = prepared(root, &env, "verify");
    let key = base.key.clone();
    assert_eq!(prepared(root, &env, "verify").key, key, "key is stable");

    // The check name is part of the key.
    assert_ne!(prepared(root, &env, "other").key, key);

    // The check declaration is part of the key.
    let mut changed = check();
    changed.commands = vec![vec!["sh".into(), "-c".into(), "false".into()]];
    let commit_id = commit(root, None, &env).unwrap();
    assert_ne!(
        prepare(root, "verify", &changed, &env, &commit_id, &[])
            .unwrap()
            .key,
        key
    );

    // A declared environment value is part of the key.
    let mut declared = check();
    declared.cache_env = vec!["VERDICT_TEST_FLAG".into()];
    let commit_id = commit(root, None, &env).unwrap();
    let without = prepare(root, "verify", &declared, &env, &commit_id, &[])
        .unwrap()
        .key;
    let mut with = env.clone();
    with.insert("VERDICT_TEST_FLAG".into(), "1".into());
    assert_ne!(
        prepare(root, "verify", &declared, &with, &commit_id, &[])
            .unwrap()
            .key,
        without
    );

    // A SEMANTIC_ENV variable is declared too, whether or not the check names it.
    let mut rustflags = env.clone();
    rustflags.insert("RUSTFLAGS".into(), "-C target-cpu=native".into());
    assert_ne!(prepared(root, &rustflags, "verify").key, key);

    // Presentation plumbing (locale, compiler-cache wrapper) never enters the key, unless the
    // check declares it explicitly.
    let mut locale = env.clone();
    locale.insert("LANG".into(), "en_US.UTF-8".into());
    locale.insert("LC_ALL".into(), "en_US.UTF-8".into());
    locale.insert("TZ".into(), "Europe/Zurich".into());
    locale.insert("RUSTC_WRAPPER".into(), "kache-corbet".into());
    assert_eq!(prepared(root, &locale, "verify").key, key);
    let mut declared_locale = check();
    declared_locale.cache_env = vec!["LANG".into()];
    let commit_id = commit(root, None, &env).unwrap();
    let without = prepare(root, "verify", &declared_locale, &env, &commit_id, &[])
        .unwrap()
        .key;
    // The declared value must differ from whatever the host already exports.
    let base_lang = env
        .get(OsStr::new("LANG"))
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    let changed_lang = if base_lang == "en_US.UTF-8" {
        "fr_FR.UTF-8"
    } else {
        "en_US.UTF-8"
    };
    let mut declared_changed = env.clone();
    declared_changed.insert("LANG".into(), changed_lang.into());
    let with = prepare(
        root,
        "verify",
        &declared_locale,
        &declared_changed,
        &commit_id,
        &[],
    )
    .unwrap()
    .key;
    assert_ne!(without, with);

    // Per-run ambient state never enters the key.
    let mut ambient = env.clone();
    for name in [
        "FORGEJO_RUN_ID",
        "ACTIONS_CACHE_URL",
        "RUNNER_TRACKING_ID",
        "INVOCATION_ID",
        "STATE_DIRECTORY",
        "RUNTIME_DIRECTORY",
        "SYSTEMD_EXEC_PID",
        "JOURNAL_STREAM",
        "SOME_UNRELATED_FLAG",
    ] {
        ambient.insert(name.into(), "1".into());
    }
    assert_eq!(prepared(root, &ambient, "verify").key, key);

    // A tool's SEMANTIC release is part of the key; its installed bytes are not.
    let tools = tempfile::tempdir().unwrap();
    let script = tools.path().join("sh");
    ccidl::testkit::write_program(&script, "#!/bin/sh\necho 'sh 9.9 (fixture one)'\n");
    let mut with_tool = env.clone();
    with_tool.insert(
        "PATH".into(),
        std::env::join_paths(
            std::iter::once(tools.path().to_path_buf())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap(),
    );
    let semantic_one = prepared(root, &with_tool, "verify").key;
    assert_ne!(semantic_one, key);
    // Same release installed differently (different bytes, same version output) keys the same.
    ccidl::testkit::write_program(
        &script,
        "#!/bin/sh\n# a different install of the same release\necho 'sh 9.9 (fixture one)'\n",
    );
    assert_eq!(prepared(root, &with_tool, "verify").key, semantic_one);
    // A different release changes the key even when the file is otherwise identical.
    ccidl::testkit::write_program(&script, "#!/bin/sh\necho 'sh 10.0 (fixture two)'\n");
    assert_ne!(prepared(root, &with_tool, "verify").key, semantic_one);
}

#[test]
fn the_tree_digest_is_identical_for_a_checkout_and_an_archive_export() {
    let fixture = fixture("tree");
    let root = fixture.path();
    let env = environment();
    let commit = commit(root, None, &env).unwrap();
    let checkout = tree_digest(root, &commit).unwrap();
    let export = tempfile::tempdir().unwrap();
    assert!(Command::new("sh")
        .arg("-c")
        .arg(format!(
            "git -C '{}' archive '{}' | tar -x -C '{}'",
            root.display(),
            commit,
            export.path().display()
        ))
        .status()
        .unwrap()
        .success());
    assert_eq!(tree_digest(export.path(), &commit).unwrap(), checkout);
    // A changed byte changes the tree, and so does a changed executable bit.
    fs::write(root.join("src/lib.rs"), "pub fn value() -> u8 { 2 }\n").unwrap();
    assert_ne!(tree_digest(root, &commit).unwrap(), checkout);
}

#[test]
fn a_committed_tree_not_the_working_tree_is_the_identity() {
    let fixture = fixture("working");
    let root = fixture.path();
    let env = environment();
    let base = prepared(root, &env, "verify");
    // An ignored build artifact does not move the tree or the key.
    fs::create_dir_all(root.join(".ccid")).unwrap();
    fs::write(root.join(".ccid/counter"), "ran\n").unwrap();
    assert_eq!(prepared(root, &env, "verify").key, base.key);
    // An untracked file the check could read refuses a verdict rather than guessing.
    fs::write(root.join("untracked.txt"), "not committed\n").unwrap();
    let commit_id = commit(root, None, &env).unwrap();
    assert!(prepare(root, "verify", &check(), &env, &commit_id, &[]).is_err());
    fs::remove_file(root.join("untracked.txt")).unwrap();
    // A tracked source edit is refused too; only resolved locks may differ.
    fs::write(root.join("src/lib.rs"), "pub fn value() -> u8 { 3 }\n").unwrap();
    assert!(prepare(root, "verify", &check(), &env, &commit_id, &[]).is_err());
    git(root, &["checkout", "--", "src/lib.rs"]);
    // A new commit moves the tree and the key.
    fs::write(root.join("src/lib.rs"), "pub fn value() -> u8 { 2 }\n").unwrap();
    git(root, &["add", "src/lib.rs"]);
    git(root, &["commit", "--quiet", "-m", "change"]);
    assert_ne!(prepared(root, &env, "verify").key, base.key);
    // A commit that does not exist and a non-commit are refused.
    assert!(commit(root, Some(&"f".repeat(40)), &env).is_err());
    assert!(commit(root, Some("not-a-commit"), &env).is_err());
}

#[test]
fn the_resolved_git_dependency_commit_is_keyed_not_the_committed_pin() {
    let fixture = fixture("deps");
    let root = fixture.path();
    let env = environment();
    let base = prepared(root, &env, "verify");
    let lock = |rev: &str| {
        format!(
            "version = 4\n[[package]]\nname = \"dep\"\nversion = \"0.1.0\"\nsource = \"git+https://example.invalid/org/dep?branch=main#{rev}\"\n"
        )
    };
    fs::write(root.join("Cargo.lock"), lock(&"1".repeat(40))).unwrap();
    git(root, &["add", "Cargo.lock"]);
    git(root, &["commit", "--quiet", "-m", "git dependency"]);
    let pinned = prepared(root, &env, "verify");
    assert_ne!(pinned.key, base.key);
    assert_eq!(
        pinned.components.git_dependencies.values().next().unwrap(),
        &"1".repeat(40)
    );
    // The committed lock still names 1, but the build resolves 2: the key follows the
    // resolved working-tree lock (P2), never the committed pin read before the float.
    fs::write(root.join("Cargo.lock"), lock(&"2".repeat(40))).unwrap();
    assert_eq!(
        git_text(root, &["show", "HEAD:Cargo.lock"]),
        lock(&"1".repeat(40)).trim()
    );
    let resolved = prepared(root, &env, "verify");
    assert_eq!(
        resolved
            .components
            .git_dependencies
            .values()
            .next()
            .unwrap(),
        &"2".repeat(40)
    );
    assert_ne!(resolved.key, pinned.key);
}

#[test]
fn a_git_package_spec_keeps_the_scheme_and_the_branch_query() {
    assert_eq!(
        git_spec(
            "https://example.invalid/org/dep.git?branch=main",
            "dep",
            "0.1.0"
        ),
        "git+https://example.invalid/org/dep.git?branch=main#dep@0.1.0"
    );
}

#[test]
fn nested_locks_are_read_and_keyed_by_their_path() {
    let fixture = fixture("nested");
    let root = fixture.path();
    fs::create_dir_all(root.join("apps/cli")).unwrap();
    fs::write(
        root.join("apps/cli/Cargo.toml"),
        "[package]\nname='cli'\nversion='0.0.0'\n",
    )
    .unwrap();
    fs::write(
        root.join("apps/cli/Cargo.lock"),
        "version = 4\n[[package]]\nname = \"nested-dep\"\nversion = \"0.1.0\"\nsource = \"git+https://example.invalid/org/nested#3333333333333333333333333333333333333333\"\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "nested lock"]);
    let env = environment();
    let prepared = prepared(root, &env, "verify");
    let deps = &prepared.components.git_dependencies;
    assert_eq!(deps.len(), 1);
    assert!(deps
        .keys()
        .next()
        .unwrap()
        .starts_with("apps/cli/Cargo.lock:nested-dep:"));
}

#[test]
fn a_record_round_trips_and_is_validated() {
    let fixture = fixture("record");
    let root = fixture.path();
    let env = environment();
    let prepared = prepared(root, &env, "verify");
    let record = Record {
        schema: SCHEMA,
        key: prepared.key.clone(),
        components: prepared.components.clone(),
        commit: prepared.commit.clone(),
        repository: "https://example.invalid/checks/record".into(),
        result: ResultWord::Success,
        producer: Producer {
            kind: ProducerKind::Lane,
            identity: Some("lane-a".into()),
        },
        tool: Tool {
            sha256: "c".repeat(64),
            source_revision: "a".repeat(40),
        },
        started_at: 10,
        finished_at: 20,
        duration_seconds: 10,
        proof: None,
    };
    let bytes = serde_json::to_vec(&record).unwrap();
    let parsed: Record = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed, record);
    parsed.validate(&prepared.key).unwrap();

    // A record whose components do not hash to its key is refused.
    let mut tampered = record.clone();
    tampered.components.tree = "d".repeat(64);
    assert!(tampered.validate(&prepared.key).is_err());
    // A record with a different key is refused.
    assert!(record.validate(&"e".repeat(64)).is_err());
    // Unknown provenance fields are refused.
    let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    raw.as_object_mut()
        .unwrap()
        .insert("run_id".into(), json!("7"));
    assert!(serde_json::from_value::<Record>(raw).is_err());
}

#[test]
fn a_hit_requires_every_component_and_a_channel_binary() {
    let fixture = fixture("lookup");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = environment();
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/lookup".into(),
    );
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    env.insert("CI".into(), "true".into());
    let prepared = prepared(root, &env, "verify");
    let tool = Tool {
        sha256: "c".repeat(64),
        source_revision: "a".repeat(40),
    };
    let record = Record {
        schema: SCHEMA,
        key: prepared.key.clone(),
        components: prepared.components.clone(),
        commit: prepared.commit.clone(),
        repository: "https://example.invalid/checks/lookup".into(),
        result: ResultWord::Success,
        producer: Producer {
            kind: ProducerKind::Ci,
            identity: None,
        },
        tool: tool.clone(),
        started_at: 10,
        finished_at: 20,
        duration_seconds: 10,
        proof: None,
    };
    let directory = store.path().join(STORE_DIR);
    write_record(&directory, &record).unwrap();
    // CI without a channel file accepts only the binary it is running; this record names
    // another one, so it is refused.
    assert_eq!(lookup(&prepared, &env).status, Status::Invalid);
    // A channel file naming another binary is refused.
    let channel_path = store.path().join("channel.json");
    channel(&channel_path, &"d".repeat(64));
    env.insert(
        "CCID_CHANNEL_FILE".into(),
        channel_path.as_os_str().to_owned(),
    );
    assert_eq!(lookup(&prepared, &env).status, Status::Invalid);
    // A channel naming this binary is a hit.
    channel(&channel_path, &tool.sha256);
    assert_eq!(lookup(&prepared, &env).status, Status::Hit);
    // A lane producer (no CI) accepts a fully matching record from its channel release.
    env.remove(OsStr::new("CI"));
    assert_eq!(lookup(&prepared, &env).status, Status::Hit);
    env.insert("CI".into(), "true".into());

    // A record with a different key never answers this check.
    let mut foreign = record.clone();
    foreign.components.tree = "e".repeat(64);
    foreign.key = foreign.components.key_hex().unwrap();
    write_record(&directory, &foreign).unwrap();
    assert_eq!(lookup(&prepared, &env).status, Status::Hit);
    // A record under this key whose components were edited is refused, never partially matched.
    let mut tampered = record.clone();
    tampered.components.tree = "f".repeat(64);
    fs::write(
        record_path(&directory, &prepared.key),
        serde_json::to_vec(&tampered).unwrap(),
    )
    .unwrap();
    assert_eq!(lookup(&prepared, &env).status, Status::Invalid);
    // Restore the exact record and the hit returns.
    write_record(&directory, &record).unwrap();
    assert_eq!(lookup(&prepared, &env).status, Status::Hit);
}

#[test]
fn a_failure_record_is_never_a_pass() {
    let fixture = fixture("failure");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = environment();
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    let channel_path = store.path().join("channel.json");
    env.insert(
        "CCID_CHANNEL_FILE".into(),
        channel_path.as_os_str().to_owned(),
    );
    let prepared = prepared(root, &env, "verify");
    let record = Record {
        schema: SCHEMA,
        key: prepared.key.clone(),
        components: prepared.components.clone(),
        commit: prepared.commit.clone(),
        repository: "unknown".into(),
        result: ResultWord::Failure,
        producer: Producer {
            kind: ProducerKind::Ci,
            identity: None,
        },
        tool: Tool {
            sha256: "c".repeat(64),
            source_revision: "a".repeat(40),
        },
        started_at: 10,
        finished_at: 20,
        duration_seconds: 10,
        proof: None,
    };
    write_record(&store.path().join(STORE_DIR), &record).unwrap();
    channel(&channel_path, &record.tool.sha256);
    assert_eq!(lookup(&prepared, &env).status, Status::Miss);
}

#[test]
#[cfg(unix)] // POSIX modes and symlinks; the Windows cross-compile gate builds this file too
fn the_store_is_group_writable_when_the_root_is() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = fixture("mode");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let directory = store.path().join(STORE_DIR);
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o2775)).unwrap();
    let mut env = environment();
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    let prepared = prepared(root, &env, "verify");
    let record = Record {
        schema: SCHEMA,
        key: prepared.key.clone(),
        components: prepared.components.clone(),
        commit: prepared.commit.clone(),
        repository: "unknown".into(),
        result: ResultWord::Success,
        producer: Producer {
            kind: ProducerKind::Lane,
            identity: None,
        },
        tool: Tool {
            sha256: "c".repeat(64),
            source_revision: "a".repeat(40),
        },
        started_at: 10,
        finished_at: 20,
        duration_seconds: 10,
        proof: None,
    };
    write_record(&directory, &record).unwrap();
    let mode = fs::metadata(record_path(&directory, &prepared.key))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o660);
}

#[test]
#[cfg(unix)] // POSIX modes and symlinks; the Windows cross-compile gate builds this file too
fn a_symlinked_record_is_never_read() {
    let fixture = fixture("symlink");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = environment();
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    let prepared = prepared(root, &env, "verify");
    let directory = store.path().join(STORE_DIR);
    fs::create_dir_all(&directory).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", record_path(&directory, &prepared.key)).unwrap();
    let lookup = lookup(&prepared, &env);
    assert_eq!(lookup.status, Status::Invalid);
}

#[test]
fn the_producer_is_explicit_or_inferred_but_never_part_of_the_key() {
    let env = Environment::new();
    assert_eq!(
        producer(Some("lane"), &env).unwrap().kind,
        ProducerKind::Lane
    );
    assert_eq!(producer(Some("ci"), &env).unwrap().kind, ProducerKind::Ci);
    assert!(producer(Some("other"), &env).is_err());
    assert_eq!(producer(None, &env).unwrap().kind, ProducerKind::Lane);
    let mut ci = Environment::new();
    ci.insert("CI".into(), "true".into());
    assert_eq!(producer(None, &ci).unwrap().kind, ProducerKind::Ci);
}

#[test]
fn a_stored_verdict_makes_the_cached_run_skip_the_check_entirely() {
    let fixture = fixture("hit");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = environment();
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/hit".into(),
    );
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    env.insert("CI".into(), "true".into());
    let commit_id = commit(root, None, &env).unwrap();
    // The manifest's declaration, not the helper's: the check identity binds it.
    let mut manifest_check = check();
    manifest_check.commands = vec![vec![
        "sh".into(),
        "-c".into(),
        "echo ran >> .ccid/counter".into(),
    ]];
    let prepared = prepare(root, "verify", &manifest_check, &env, &commit_id, &[]).unwrap();
    let tool = Tool {
        sha256: "c".repeat(64),
        source_revision: "a".repeat(40),
    };
    let channel_path = store.path().join("channel.json");
    channel(&channel_path, &tool.sha256);
    env.insert(
        "CCID_CHANNEL_FILE".into(),
        channel_path.as_os_str().to_owned(),
    );
    write_record(
        &store.path().join(STORE_DIR),
        &Record {
            schema: SCHEMA,
            key: prepared.key.clone(),
            components: prepared.components.clone(),
            commit: prepared.commit.clone(),
            repository: "https://example.invalid/checks/hit".into(),
            result: ResultWord::Success,
            producer: Producer {
                kind: ProducerKind::Ci,
                identity: Some("runner".into()),
            },
            tool,
            started_at: 10,
            finished_at: 20,
            duration_seconds: 10,
            proof: None,
        },
    )
    .unwrap();
    // A full cached run answers from the store: no moon, no check, but the receipt the job asserts.
    crate::cached::run_cached_with_environment(
        root,
        Path::new(".ci/ccid.toml"),
        &["verify".to_owned()],
        false,
        false,
        false,
        env,
    )
    .unwrap();
    assert!(
        !root.join(".ccid/counter").exists(),
        "the check must not run on a verdict hit"
    );
    assert!(root.join(".ccid/results/verify.jsonl").is_file());
    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(".ccid/cache-metrics.json")).unwrap()).unwrap();
    assert_eq!(metrics["checks"][0]["status"], "cached");
    assert_eq!(metrics["checks"][0]["computed"], 0);
}

#[test]
fn require_hit_plans_exit_zero_only_when_the_stored_verdict_hits() {
    let fixture = fixture("hit");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = environment();
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/hit".into(),
    );
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    env.insert("CI".into(), "true".into());
    let commit_id = commit(root, None, &env).unwrap();
    // The manifest's declaration, not the helper's: the check identity binds it.
    let mut manifest_check = check();
    manifest_check.commands = vec![vec![
        "sh".into(),
        "-c".into(),
        "echo ran >> .ccid/counter".into(),
    ]];
    let prepared = prepare(root, "verify", &manifest_check, &env, &commit_id, &[]).unwrap();
    let tool = Tool {
        sha256: "c".repeat(64),
        source_revision: "a".repeat(40),
    };
    let channel_path = store.path().join("channel.json");
    channel(&channel_path, &tool.sha256);
    env.insert(
        "CCID_CHANNEL_FILE".into(),
        channel_path.as_os_str().to_owned(),
    );
    let plan_run = |env: &Environment| {
        crate::cached::run_cached_with_environment(
            root,
            Path::new(".ci/ccid.toml"),
            &["verify".to_owned()],
            true,
            false,
            true,
            env.clone(),
        )
    };
    assert!(
        plan_run(&env).is_err(),
        "no verdict yet: --require-hit must fail"
    );
    write_record(
        &store.path().join(STORE_DIR),
        &Record {
            schema: SCHEMA,
            key: prepared.key.clone(),
            components: prepared.components.clone(),
            commit: prepared.commit.clone(),
            repository: "https://example.invalid/checks/hit".into(),
            result: ResultWord::Success,
            producer: Producer {
                kind: ProducerKind::Ci,
                identity: Some("runner".into()),
            },
            tool,
            started_at: 10,
            finished_at: 20,
            duration_seconds: 10,
            proof: None,
        },
    )
    .unwrap();
    plan_run(&env).expect("the stored verdict hits: --require-hit passes");
    assert!(!root.join(".ccid/counter").exists(), "a plan runs nothing");
}

#[test]
fn a_compiler_selector_is_its_program_and_flags_stay_declared() {
    let fixture = fixture("cc");
    let root = fixture.path();
    let env = environment();
    let commit_id = commit(root, None, &env).unwrap();
    let plain = prepare(root, "verify", &check(), &env, &commit_id, &[]).unwrap();
    // A cache wrapper in front of the same compiler changes no result.
    let mut wrapper = env.clone();
    wrapper.insert("CC".into(), "sccache-corbet cc".into());
    assert_eq!(
        prepare(root, "verify", &check(), &wrapper, &commit_id, &[])
            .unwrap()
            .key,
        plain.key
    );
    // Flags in the selector are semantic and are keyed verbatim.
    let mut flags = env.clone();
    flags.insert("CC".into(), "cc -m32".into());
    assert_ne!(
        prepare(root, "verify", &check(), &flags, &commit_id, &[])
            .unwrap()
            .key,
        plain.key
    );
}

#[test]
fn a_plan_reports_bypass_reasons_without_running_anything() {
    let fixture = fixture("plan");
    let root = fixture.path();
    let mut opt_out = check();
    opt_out.cache_pure = Some(false);
    assert_eq!(
        plan_bypass(&opt_out, &crate::cached::executor_check(&opt_out), root).as_deref(),
        Some("declares cache_pure = false")
    );
    fs::write(
        root.join(".ci/volatile.sh"),
        "set -e\ncurl -fsS https://x.invalid\n",
    )
    .unwrap();
    let mut volatile = check();
    volatile.commands = vec![vec!["bash".into(), ".ci/volatile.sh".into()]];
    let reason = plan_bypass(&volatile, &crate::cached::executor_check(&volatile), root).unwrap();
    assert!(reason.contains("curl"), "{reason}");
    // A check that declares itself pure is keyed although the scan reads its script as network use:
    // the declaration is the check owner's override, as in cmnp's own result cache.
    let mut declared = volatile.clone();
    declared.cache_pure = Some(true);
    assert!(
        plan_bypass(&declared, &crate::cached::executor_check(&declared), root).is_none(),
        "cache_pure = true overrides the purity scan"
    );
    // A plain deterministic check has no bypass reason.
    assert!(plan_bypass(&check(), &crate::cached::executor_check(&check()), root).is_none());
}

#[test]
fn a_pass_from_another_producing_binary_is_refreshed_not_kept_forever() {
    let fixture = fixture("refresh");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = environment();
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/refresh".into(),
    );
    env.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().as_os_str().to_owned(),
    );
    let commit_id = commit(root, None, &env).unwrap();
    let prepared = prepare(root, "verify", &check(), &env, &commit_id, &[]).unwrap();
    let producer = Producer {
        kind: ProducerKind::Lane,
        identity: Some("lane".into()),
    };
    let previous = Tool {
        sha256: "a".repeat(64),
        source_revision: "b".repeat(40),
    };
    write_record(
        &store.path().join(STORE_DIR),
        &Record {
            schema: SCHEMA,
            key: prepared.key.clone(),
            components: prepared.components.clone(),
            commit: prepared.commit.clone(),
            repository: "https://example.invalid/checks/refresh".into(),
            result: ResultWord::Success,
            producer: producer.clone(),
            tool: previous.clone(),
            started_at: 10,
            finished_at: 20,
            duration_seconds: 10,
            proof: None,
        },
    )
    .unwrap();
    // A different producing binary computes the same pass (as after a channel bump): its own
    // success must replace the provenance so its channel accepts the record.
    record_success(
        std::slice::from_ref(&prepared),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &producer,
        30,
        &env,
    )
    .unwrap();
    let record = read_record(&store.path().join(STORE_DIR), &prepared.key)
        .unwrap()
        .unwrap();
    assert_eq!(record.result, ResultWord::Success);
    assert_ne!(record.tool, previous);
    assert_eq!(record.tool, own_tool().unwrap());
    // A second success from the same binary keeps the record (idempotent).
    record_success(
        std::slice::from_ref(&prepared),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &producer,
        40,
        &env,
    )
    .unwrap();
    assert_eq!(
        read_record(&store.path().join(STORE_DIR), &prepared.key)
            .unwrap()
            .unwrap()
            .tool,
        own_tool().unwrap()
    );
}

/// Two installations of the same tool release with different bytes: the upstream rustup /
/// nixpkgs split the verdict key must not see. Same semantic output, different files.
fn host_profile(directory: &Path, marker: &str, rustc_release: &str) {
    fs::create_dir_all(directory).unwrap();
    let write = |name: &str, body: String| {
        let path = directory.join(name);
        ccidl::testkit::write_program(&path, body);
    };
    write(
        "sh",
        format!("#!/bin/sh\n# {marker}\necho 'sh 5.2.37 (fixture release)'\n"),
    );
    write(
        "rustc",
        format!(
            "#!/bin/sh\n# {marker}\ncat <<'EOF'\nrustc 1.99.1 (58cf8f9c3 2026-10-13)\nbinary: rustc\ncommit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67\ncommit-date: 2026-10-13\nhost: x86_64-unknown-linux-gnu\nrelease: 1.99.1\nchannel: {rustc_release}\nLLVM version: 23.1.1\nEOF\n"
        ),
    );
    write(
        "cargo",
        format!(
            "#!/bin/sh\n# {marker}\ncat <<'EOF'\ncargo 1.99.1 (5f94df478 2026-08-27)\nrelease: 1.99.1\ncommit-hash: 5f94df478b2b4a5c4c9a9f9c8f9e1d2c3b4a5f60\ncommit-date: 2026-08-27\nhost: x86_64-unknown-linux-gnu\nlibgit2: 1.9.2 (sys:0.20.2 vendored)\nlibcurl: 8.14.1 (sys:0.4.83+curl-8.14.1)\nssl: OpenSSL 3.5.1 1 Jul 2025\nos: {marker}\nEOF\n"
        ),
    );
}

#[test]
fn two_host_profiles_of_the_same_release_share_a_verdict_key() {
    let fixture = fixture("profiles");
    let root = fixture.path();
    let tools = tempfile::tempdir().unwrap();
    let upstream = tools.path().join("upstream");
    let nixpkgs = tools.path().join("nixpkgs");
    host_profile(&upstream, "upstream rustup install", "stable");
    host_profile(&nixpkgs, "nixpkgs rustup install (patchelf'd)", "stable");
    let mut check = check();
    check.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    check.cache_tools = vec![
        vec!["sh".into(), "--version".into()],
        vec!["rustc".into(), "-vV".into()],
        vec!["cargo".into(), "-vV".into()],
    ];
    let commit_id = commit(root, None, &environment()).unwrap();
    let with_path = |directory: &Path| {
        let mut env = environment();
        env.insert(
            "PATH".into(),
            std::env::join_paths(
                std::iter::once(directory.to_path_buf())
                    .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
            )
            .unwrap(),
        );
        env
    };
    let key = |directory: &Path| {
        prepare(
            root,
            "verify",
            &check,
            &with_path(directory),
            &commit_id,
            &[],
        )
        .unwrap()
        .key
    };
    assert_eq!(
        key(&upstream),
        key(&nixpkgs),
        "the same tool release on two hosts keys the same"
    );
    // A different compiler release on one host still changes the key.
    host_profile(&nixpkgs, "nixpkgs rustup install (patchelf'd)", "different");
    assert_ne!(key(&upstream), key(&nixpkgs));
}

#[test]
fn rustup_never_enters_the_key() {
    let fixture = fixture("rustup-drop");
    let root = fixture.path();
    let tools = tempfile::tempdir().unwrap();
    let nightly = tools.path().join("nightly-rustc");
    let write_nightly = |release: &str| {
        let body = format!(
            "#!/bin/sh\ncat <<'EOF'\nrustc 1.99.0-nightly ({release} 2026-01-01)\nbinary: rustc\ncommit-hash: {}\ncommit-date: 2026-01-01\nhost: x86_64-unknown-linux-gnu\nrelease: 1.99.0-nightly\nLLVM version: 21.1.8\nEOF\n",
            "b".repeat(40)
        );
        ccidl::testkit::write_program(&nightly, body);
    };
    write_nightly("one");
    let with_rustup = |directory: &Path, marker: &str| {
        let rustup = directory.join("rustup");
        let body = format!("#!/bin/sh\n# {marker}\necho '{}'\n", nightly.display());
        ccidl::testkit::write_program(&rustup, body);
        let mut env = environment();
        env.insert(
            "PATH".into(),
            std::env::join_paths(
                std::iter::once(directory.to_path_buf())
                    .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
            )
            .unwrap(),
        );
        env
    };
    let profile_a = tempfile::tempdir().unwrap();
    let profile_b = tempfile::tempdir().unwrap();
    let env_a = with_rustup(profile_a.path(), "rustup release one");
    let env_b = with_rustup(profile_b.path(), "a patchelf'd rustup release one");
    let mut check = check();
    check.cache_tools = vec![vec![
        "rustup".into(),
        "run".into(),
        "nightly".into(),
        "rustc".into(),
        "-vV".into(),
    ]];
    let commit_id = commit(root, None, &environment()).unwrap();
    let key_a = prepare(root, "verify", &check, &env_a, &commit_id, &[])
        .unwrap()
        .key;
    let key_b = prepare(root, "verify", &check, &env_b, &commit_id, &[])
        .unwrap()
        .key;
    assert_eq!(
        key_a, key_b,
        "rustup's own bytes and version are not a build input"
    );
    write_nightly("two");
    let key_c = prepare(root, "verify", &check, &env_a, &commit_id, &[])
        .unwrap()
        .key;
    assert_ne!(
        key_a, key_c,
        "the nightly compiler release is a build input"
    );
}

#[test]
fn producer_build_paths_do_not_enter_check_identity() {
    let fixture = fixture("identity-paths");
    let root = fixture.path();
    let env = environment();
    let check = crate::Check {
        kind: "commands".into(),
        cache_env: vec!["LD_LIBRARY_PATH".into()],
        ..Default::default()
    };
    let mut ci = env.clone();
    ci.insert("LD_LIBRARY_PATH".into(), "/nix/store/clang/lib:".into());
    let mut lane = env.clone();
    lane.insert(
        "LD_LIBRARY_PATH".into(),
        format!(
            "/nix/store/clang/lib:{}:/home/lane/.rustup/toolchains/stable/lib:",
            root.join("target/release").display()
        )
        .into(),
    );
    lane.insert("CARGO_TARGET_DIR".into(), root.join("target").into());
    lane.insert("RUSTUP_HOME".into(), "/home/lane/.rustup".into());
    let first = check_identity_payload(&check, &ci, root).unwrap();
    let second = check_identity_payload(&check, &lane, root).unwrap();
    assert_eq!(first, second, "producer build locators are not inputs");
    // A genuinely different library path is still an input.
    let mut other = ci.clone();
    other.insert("LD_LIBRARY_PATH".into(), "/nix/store/other/lib:".into());
    assert_ne!(first, check_identity_payload(&check, &other, root).unwrap());
}

#[test]
fn repository_provenance_is_the_path_not_the_transport_alias() {
    for raw in [
        "https://git.example/org/repo",
        "https://git.example/org/repo.git",
        "https://forge.example/org/repo",
        "https://forge.example.internal/org/repo.git",
        "https://user@git.example:8443/org/repo.git",
        "git@git.example:org/repo.git",
        "org/repo",
    ] {
        assert_eq!(canonical_repository(raw), "org/repo", "{raw}");
    }
    assert_eq!(canonical_repository("unknown"), "unknown");
}

/// A `fleet = true` verdict is specific to its fleet data: the digest enters the key through the
/// normalised `cache_env`, a check without the field keys exactly as before, and a fleet check
/// is never keyed without a digest.
#[test]
fn the_fleet_digest_keys_fleet_checks_and_only_them() {
    let fixture = fixture("fleet-key");
    let root = fixture.path();
    let mut env = environment();
    for name in [
        crate::fleet::FLEET_DIGEST_ENV,
        crate::fleet::FLEET_FILE_ENV,
        crate::fleet::FLEET_KEYED_ENV,
    ] {
        env.remove(OsStr::new(name));
    }
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/fleet-key".into(),
    );
    let commit_id = commit(root, None, &env).unwrap();
    let key = |check: &crate::Check, env: &Environment| {
        prepare(root, "verify", check, env, &commit_id, &[]).map(|entry| entry.key)
    };
    let plain = check();
    let mut reads = check();
    reads.fleet = true;
    let mut checks = BTreeMap::from([("verify".to_owned(), reads)]);
    crate::fleet::normalise(&mut checks).unwrap();
    let reads = checks.remove("verify").unwrap();
    let with = |digest: &str| {
        let mut env = env.clone();
        env.insert(crate::fleet::FLEET_DIGEST_ENV.into(), digest.into());
        env
    };
    let error = key(&reads, &env).unwrap_err().to_string();
    assert!(
        error.contains("never keyed without CCID_FLEET_DIGEST"),
        "{error}"
    );
    let first = key(&reads, &with(&"a".repeat(64))).unwrap();
    assert_eq!(first, key(&reads, &with(&"a".repeat(64))).unwrap());
    assert_ne!(first, key(&reads, &with(&"b".repeat(64))).unwrap());
    // A check without fleet = true never sees the digest in its key.
    let baseline = key(&plain, &env).unwrap();
    assert_eq!(baseline, key(&plain, &with(&"a".repeat(64))).unwrap());
    assert_ne!(baseline, first);
    let identity = check_identity_payload(&plain, &with(&"a".repeat(64)), root).unwrap();
    assert!(identity["declaration"].get("fleet").is_none(), "{identity}");
    let identity = check_identity_payload(&reads, &with(&"a".repeat(64)), root).unwrap();
    assert_eq!(identity["declaration"]["fleet"], json!(true));
    assert_eq!(
        identity["env"][crate::fleet::FLEET_DIGEST_ENV],
        json!("a".repeat(64))
    );
}

/// The release channel with fleet data still parses for record acceptance (`channel_accepts`).
#[test]
fn the_release_channel_with_fleet_data_still_names_its_releases() {
    let channel: Channel =
        serde_json::from_slice(include_bytes!("../../../../channel.json")).unwrap();
    assert!(is_hex(&channel.default.revision, 40));
    assert!(is_hex(&channel.default.sha256, 64));
    assert!(channel
        .classes
        .values()
        .all(|entry| is_hex(&entry.sha256, 64)));
}

/// A poppler-style tool: it answers `-v` and fails `--version` (and with no arguments).
fn poppler_tool(directory: &Path, release: &str) {
    let body = format!(
        "#!/bin/sh\nif [ \"$1\" = '-v' ]; then echo 'poppler-tool version {release} (fixture)'; exit 0; fi\necho 'usage: poppler-tool [-v]' >&2\nexit 1\n"
    );
    ccidl::testkit::write_program(&directory.join("poppler-tool"), body);
}

/// A tool that answers both `--version` and `-v`, with different text each.
fn both_tool(directory: &Path) {
    let body = "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo 'both-tool version 1.0 (long)'; exit 0; fi\nif [ \"$1\" = '-v' ]; then echo 'both-tool v1.0 (short)'; exit 0; fi\nexit 1\n";
    ccidl::testkit::write_program(&directory.join("both-tool"), body);
}

fn tool_path_env(env: &Environment, directory: &Path) -> Environment {
    let mut with_tool = env.clone();
    with_tool.insert(
        "PATH".into(),
        std::env::join_paths(
            std::iter::once(directory.to_path_buf())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap(),
    );
    with_tool
}

#[test]
fn the_declared_cache_tools_argv_is_the_version_query_with_a_dash_v_fallback() {
    let fixture = fixture("tool-probe");
    let root = fixture.path();
    let tools = tempfile::tempdir().unwrap();
    poppler_tool(tools.path(), "24.02.0");
    let env = tool_path_env(&environment(), tools.path());
    let commit_id = commit(root, None, &env).unwrap();

    // The declared query runs verbatim: a tool that only answers `-v` gets a verdict.
    // (On the old code this prepare fails: `--version` is the only probe.)
    let mut declared = check();
    declared.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    declared.cache_tools = vec![vec!["poppler-tool".into(), "-v".into()]];
    let verbatim = prepare(root, "verify", &declared, &env, &commit_id, &[]).unwrap();
    // A different release of the same tool changes the key.
    poppler_tool(tools.path(), "25.04.0");
    assert_ne!(
        prepare(root, "verify", &declared, &env, &commit_id, &[])
            .unwrap()
            .key,
        verbatim.key
    );
    poppler_tool(tools.path(), "24.02.0");

    // A bare program name falls back from `--version` to `-v`: the same tool release
    // keys the same digest whether the manifest declares the query or not.
    // (On the old code this prepare fails too.)
    let mut bare = check();
    bare.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    bare.cache_tools = vec![vec!["poppler-tool".into()]];
    let fallback = prepare(root, "verify", &bare, &env, &commit_id, &[]).unwrap();
    assert_eq!(
        fallback.components.toolchain["poppler-tool"],
        verbatim.components.toolchain["poppler-tool"]
    );

    // `--version` still wins when the tool answers it: the fallback never shadows the
    // primary query.
    both_tool(tools.path());
    let long = format!("{:x}", Sha256::digest("both-tool version 1.0 (long)"));
    let short = format!("{:x}", Sha256::digest("both-tool v1.0 (short)"));
    assert_ne!(long, short);
    let mut bare_both = check();
    bare_both.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    bare_both.cache_tools = vec![vec!["both-tool".into()]];
    assert_eq!(
        prepare(root, "verify", &bare_both, &env, &commit_id, &[])
            .unwrap()
            .components
            .toolchain["both-tool"],
        long
    );
    let mut declared_both = check();
    declared_both.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    declared_both.cache_tools = vec![vec!["both-tool".into(), "-v".into()]];
    assert_eq!(
        prepare(root, "verify", &declared_both, &env, &commit_id, &[])
            .unwrap()
            .components
            .toolchain["both-tool"],
        short
    );
}

/// A tool whose `-v` exits 0 without printing anything (and which fails `--version`).
fn silent_tool(directory: &Path) {
    let body = "#!/bin/sh\nif [ \"$1\" = '-v' ]; then exit 0; fi\necho 'usage: silent-tool [-v]' >&2\nexit 1\n";
    ccidl::testkit::write_program(&directory.join("silent-tool"), body);
}

#[test]
fn a_silent_dash_v_is_not_a_tool_identity() {
    let fixture = fixture("tool-probe");
    let root = fixture.path();
    let tools = tempfile::tempdir().unwrap();
    silent_tool(tools.path());
    let env = tool_path_env(&environment(), tools.path());
    let commit_id = commit(root, None, &env).unwrap();

    // The `-v` fallback exits 0 but prints nothing: there is no identity, so the
    // bare program gets no verdict instead of keying every release to "".
    // (On the old code this prepare succeeds with the empty-string identity.)
    let mut bare = check();
    bare.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    bare.cache_tools = vec![vec!["silent-tool".into()]];
    assert!(
        prepare(root, "verify", &bare, &env, &commit_id, &[]).is_err(),
        "a tool silent on -v must get no verdict"
    );

    // The same holds when `-v` is the declared query: verbatim silence is not an answer.
    let mut declared = check();
    declared.commands = vec![vec!["sh".into(), "-c".into(), "true".into()]];
    declared.cache_tools = vec![vec!["silent-tool".into(), "-v".into()]];
    assert!(
        prepare(root, "verify", &declared, &env, &commit_id, &[]).is_err(),
        "a declared query printing nothing must get no verdict"
    );
}

#[test]
fn systemd_unit_directories_never_enter_the_semantic_environment() {
    let fixture = fixture("unit-layout");
    let root = fixture.path();
    let env = environment();
    let commit_id = commit(root, None, &env).unwrap();
    // Even declared, the per-unit directories are not inputs: a `StateDirectory=` or
    // `RuntimeDirectory=` layout must never split the ledger.
    // (On the old code the three keys below differ: declared values are keyed.)
    let mut declared = check();
    declared.cache_env = vec!["STATE_DIRECTORY".into(), "RUNTIME_DIRECTORY".into()];
    let base = prepare(root, "verify", &declared, &env, &commit_id, &[]).unwrap();
    let mut unit = env.clone();
    unit.insert("STATE_DIRECTORY".into(), "/var/lib/ccid-runner".into());
    unit.insert("RUNTIME_DIRECTORY".into(), "/run/ccid-runner".into());
    assert_eq!(
        prepare(root, "verify", &declared, &unit, &commit_id, &[])
            .unwrap()
            .key,
        base.key
    );
    // A different unit layout keys the same too.
    let mut other = env.clone();
    other.insert("STATE_DIRECTORY".into(), "/var/lib/other-unit".into());
    other.insert("RUNTIME_DIRECTORY".into(), "/run/other-unit".into());
    assert_eq!(
        prepare(root, "verify", &declared, &other, &commit_id, &[])
            .unwrap()
            .key,
        base.key
    );
    // Neither name reaches the hashed payload.
    let payload = check_identity_payload(&declared, &unit, root).unwrap();
    let names: Vec<&str> = payload["env"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert!(!names.contains(&"STATE_DIRECTORY"));
    assert!(!names.contains(&"RUNTIME_DIRECTORY"));
}

// ---- narrowed keys: a check keyed on its MEASURED read-set (see `narrowing`) ----

/// The ordinary fixture plus two top-level entries a measurement classifies as unread.
fn narrow_fixture(name: &str) -> tempfile::TempDir {
    let fixture = fixture(name);
    let root = fixture.path();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/guide.md"), "# guide\n").unwrap();
    fs::write(root.join("README.md"), "# readme\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "docs"]);
    fixture
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", message]);
}

/// The check as `ccid measure-inputs` would leave it for the tree at HEAD: inputs and provenance
/// (a local test build reports `unversioned`, which a key refuses, so the tool is a revision).
fn measured(root: &Path, _env: &Environment) -> crate::Check {
    let mut check = check();
    check.cache_inputs = Some(vec!["src/**".into(), "Cargo.toml".into(), ".ci/**".into()]);
    let globs = check.cache_inputs.clone().unwrap();
    let mut provenance = measured_provenance(root, &check, &globs, false).unwrap();
    provenance.tool = "a".repeat(40);
    check.cache_inputs_measured = Some(provenance);
    check
}

#[test]
fn measure_inputs_provenance_is_what_the_key_expects() {
    let fixture = narrow_fixture("narrow-provenance");
    let root = fixture.path();
    let env = environment();
    let mut declared = check();
    declared.cache_inputs = Some(vec!["src/**".into()]);
    let provenance = measured_provenance(root, &declared, &["src/**".to_owned()], false).unwrap();
    assert_eq!(provenance.tool, SOURCE_REVISION);
    assert_eq!(
        provenance.commands,
        crate::narrowing::commands_digest(&declared).unwrap()
    );
    let head = commit(root, None, &env).unwrap();
    assert_eq!(provenance.layout, layout_of(root, &head, false).unwrap());
    // The printed line, put on the check, narrows the key (once the tool is a released ccid).
    let mut released = provenance.clone();
    released.tool = "a".repeat(40);
    released.validate().unwrap();
    declared.cache_inputs_measured = Some(released);
    assert_eq!(prepared_for(root, &env, &declared).scope(), "read-set");
    // A local build is refused when the key is computed: whole tree, with the reason reported.
    declared.cache_inputs_measured = Some(provenance);
    if SOURCE_REVISION == "unversioned" {
        assert_eq!(prepared_for(root, &env, &declared).scope(), "tree");
    }
}

fn prepared_for(root: &Path, env: &Environment, check: &crate::Check) -> Prepared {
    let commit_id = commit(root, None, env).unwrap();
    prepare(root, "verify", check, env, &commit_id, &[]).unwrap()
}

fn store_environment(store: &Path) -> Environment {
    let mut env = environment();
    env.insert(
        "CI_REPOSITORY_URL".into(),
        "https://example.invalid/checks/narrowed".into(),
    );
    env.insert("CCID_RESULT_CACHE".into(), store.as_os_str().to_owned());
    env
}

fn record_for(prepared: &Prepared) -> Record {
    Record {
        schema: SCHEMA,
        key: prepared.key.clone(),
        components: prepared.components.clone(),
        commit: prepared.commit.clone(),
        repository: "example.invalid/checks/narrowed".into(),
        result: ResultWord::Success,
        producer: Producer {
            kind: ProducerKind::Ci,
            identity: None,
        },
        tool: own_tool().unwrap(),
        started_at: 10,
        finished_at: 20,
        duration_seconds: 10,
        proof: prepared.read_set_size().map(|(files, of)| Proof {
            method: crate::narrowing::PROOF.to_owned(),
            files,
            of,
        }),
    }
}

/// A check that lists the root and stats README.md without opening it (as `ccid measure-inputs`
/// leaves it: README.md is an input, docs/ was only seen by name). A change to docs/ is skipped. A
/// change to README.md reruns, whether its content changes (a stat sees its size; the content is
/// keyed) or its kind (a listing and a stat both see it).
#[test]
fn a_root_listing_check_skips_listed_only_changes_and_reruns_for_a_stated_file() {
    let fixture = narrow_fixture("narrow-root-listing");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let directory = store.path().join(STORE_DIR);
    let mut listing = check();
    listing.cache_inputs = Some(vec![
        "src/**".into(),
        "Cargo.toml".into(),
        ".ci/**".into(),
        "README.md".into(),
    ]);
    let globs = listing.cache_inputs.clone().unwrap();
    let mut provenance = measured_provenance(root, &listing, &globs, true).unwrap();
    provenance.tool = "a".repeat(40);
    assert!(provenance.root_listed);
    listing.cache_inputs_measured = Some(provenance);

    let first = prepared_for(root, &env, &listing);
    assert_eq!(first.scope(), "read-set");
    assert!(first.components.read_set.as_ref().unwrap().root_listed);
    write_record(&directory, &record_for(&first)).unwrap();

    // Content below a top-level entry the check only saw by name: the same key, a hit.
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(root, "docs only");
    let docs = prepared_for(root, &env, &listing);
    assert_eq!(docs.key, first.key, "listed-only content is not an input");
    assert_eq!(lookup(&docs, &env).status, Status::Hit);

    // The stated file's content: a new key, the check runs.
    fs::write(root.join("README.md"), "# readme, revised\n").unwrap();
    commit_all(root, "readme content");
    let content = prepared_for(root, &env, &listing);
    assert_eq!(content.scope(), "read-set");
    assert_ne!(content.key, first.key, "a stated file's content is keyed");
    assert_eq!(lookup(&content, &env).status, Status::Miss);

    // The stated file's kind: README.md becomes a directory. The listing digest moves, so the
    // whole tree is the key, and the check runs.
    fs::remove_file(root.join("README.md")).unwrap();
    fs::create_dir_all(root.join("README.md")).unwrap();
    fs::write(root.join("README.md/index.md"), "# readme\n").unwrap();
    commit_all(root, "readme kind");
    let kind = prepared_for(root, &env, &listing);
    assert_eq!(kind.scope(), "tree");
    assert_eq!(lookup(&kind, &env).status, Status::Miss);
}

#[test]
fn a_commit_outside_the_read_set_reuses_the_verdict_and_one_inside_reruns() {
    let fixture = narrow_fixture("narrow-reuse");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let directory = store.path().join(STORE_DIR);
    let narrowed = measured(root, &env);

    let first = prepared_for(root, &env, &narrowed);
    assert_eq!(first.scope(), "read-set");
    assert!(first.components.read_set.is_some());
    assert_eq!(lookup(&first, &env).status, Status::Miss);
    write_record(&directory, &record_for(&first)).unwrap();
    assert_eq!(lookup(&first, &env).status, Status::Hit);

    // The same check without provenance keys the whole tree: the baseline this improves on.
    let mut guessed = narrowed.clone();
    guessed.cache_inputs_measured = None;
    let whole_first = prepared_for(root, &env, &guessed);
    assert_eq!(whole_first.scope(), "tree");
    write_record(&directory, &record_for(&whole_first)).unwrap();

    // A commit that touches only files the check does not read (a page, a readme).
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    fs::write(root.join("README.md"), "# readme, revised\n").unwrap();
    commit_all(root, "docs only");
    let second = prepared_for(root, &env, &narrowed);
    assert_ne!(second.commit, first.commit);
    assert_eq!(second.scope(), "read-set");
    assert_eq!(second.key, first.key, "outside the read-set: the same key");
    assert_eq!(lookup(&second, &env).status, Status::Hit);
    let whole_second = prepared_for(root, &env, &guessed);
    assert_ne!(whole_second.key, whole_first.key);
    assert_eq!(lookup(&whole_second, &env).status, Status::Miss);

    // A commit that touches a file the check reads.
    fs::write(root.join("src/lib.rs"), "pub fn value() -> u8 { 2 }\n").unwrap();
    commit_all(root, "source");
    let third = prepared_for(root, &env, &narrowed);
    assert_eq!(third.scope(), "read-set");
    assert_ne!(third.key, first.key, "inside the read-set: a new key");
    assert_eq!(lookup(&third, &env).status, Status::Miss);

    // So does one that touches a script under .ci/ or the declared manifest.
    let before = third.key.clone();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='verdict-fixture'\nversion='0.0.1'\nedition='2021'\n",
    )
    .unwrap();
    commit_all(root, "manifest");
    assert_ne!(prepared_for(root, &env, &narrowed).key, before);
}

#[test]
fn a_changed_check_toolchain_or_lock_is_never_reused() {
    let fixture = narrow_fixture("narrow-rekey");
    let root = fixture.path();
    let env = environment();
    let narrowed = measured(root, &env);
    let base = prepared_for(root, &env, &narrowed);
    assert_eq!(base.scope(), "read-set");

    // The commands changed after the inputs were measured: the measurement no longer describes
    // the check, so it is keyed on the whole tree (and differs from the narrowed key).
    let mut edited = narrowed.clone();
    edited.commands = vec![vec!["sh".into(), "-c".into(), "false".into()]];
    let rekeyed = prepared_for(root, &env, &edited);
    assert_eq!(rekeyed.scope(), "tree");
    assert_ne!(rekeyed.key, base.key);
    assert!(rekeyed.components.read_set.is_none());
    // A list edited by hand after the measurement is not the measured list.
    let mut hand_edited = narrowed.clone();
    hand_edited.cache_inputs = Some(vec!["src/**".into(), ".ci/**".into()]);
    assert_eq!(prepared_for(root, &env, &hand_edited).scope(), "tree");
    // ... and a docs-only commit then reruns it, until it is measured again.
    let docs_before = rekeyed.key.clone();
    fs::write(root.join("README.md"), "# readme, again\n").unwrap();
    commit_all(root, "docs");
    assert_ne!(prepared_for(root, &env, &edited).key, docs_before);
    let base = prepared_for(root, &env, &narrowed);
    assert_eq!(base.scope(), "read-set");

    // A different release of a tool the check uses is a different key, narrowed or not.
    let tools = tempfile::tempdir().unwrap();
    let script = tools.path().join("sh");
    ccidl::testkit::write_program(&script, "#!/bin/sh\necho 'sh 9.9 (fixture one)'\n");
    let mut with_tool = env.clone();
    with_tool.insert(
        "PATH".into(),
        tool_path_env(&env, tools.path())
            .remove(OsStr::new("PATH"))
            .unwrap(),
    );
    let one = prepared_for(root, &with_tool, &narrowed);
    assert_eq!(one.scope(), "read-set");
    assert_ne!(one.key, base.key);
    ccidl::testkit::write_program(&script, "#!/bin/sh\necho 'sh 10.0 (fixture two)'\n");
    assert_ne!(prepared_for(root, &with_tool, &narrowed).key, one.key);

    // A lock outside the declared globs is still keyed: no narrow declaration can leave it out.
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"verdict-fixture\"\nversion = \"0.0.1\"\n",
    )
    .unwrap();
    commit_all(root, "lock");
    let moved = prepared_for(root, &env, &narrowed);
    assert_eq!(moved.scope(), "read-set");
    assert_ne!(moved.key, base.key);
}

#[test]
fn an_input_outside_the_measured_set_seen_when_the_check_runs_fails_closed() {
    let fixture = narrow_fixture("narrow-closed");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let directory = store.path().join(STORE_DIR);
    let narrowed = measured(root, &env);
    let base = prepared_for(root, &env, &narrowed);
    assert_eq!(base.scope(), "read-set");

    // A working tree that differs from the commit outside the read-set is still refused: the
    // check could read it, and the key cannot name it.
    fs::write(root.join("docs/guide.md"), "# edited, not committed\n").unwrap();
    let commit_id = commit(root, None, &env).unwrap();
    assert!(prepare(root, "verify", &narrowed, &env, &commit_id, &[]).is_err());
    git(root, &["checkout", "--quiet", "--", "docs/guide.md"]);
    fs::write(root.join("scratch.txt"), "untracked\n").unwrap();
    assert!(prepare(root, "verify", &narrowed, &env, &commit_id, &[]).is_err());
    fs::remove_file(root.join("scratch.txt")).unwrap();

    // A check that wrote into the tree outside its read-set while it ran leaves no pass, even
    // though the narrowed digest did not move.
    let run = prepared_for(root, &env, &narrowed);
    fs::write(root.join("docs/guide.md"), "# written by the check\n").unwrap();
    let producer = Producer {
        kind: ProducerKind::Lane,
        identity: None,
    };
    let proven = BTreeMap::from([("verify".to_owned(), true)]);
    record_success(&[run], &BTreeSet::new(), &proven, &producer, 0, &env).unwrap();
    assert!(read_record(&directory, &base.key).unwrap().is_none());
    git(root, &["checkout", "--quiet", "--", "docs/guide.md"]);
    // The same run without the write is recorded.
    let clean = prepared_for(root, &env, &narrowed);
    record_success(&[clean], &BTreeSet::new(), &proven, &producer, 0, &env).unwrap();
    assert!(read_record(&directory, &base.key).unwrap().is_some());

    // A top-level entry the measurement never saw is an input outside the measured set: the
    // narrowing is invalidated and the whole tree is keyed, so even a "docs" commit reruns.
    fs::create_dir_all(root.join("fixtures")).unwrap();
    fs::write(root.join("fixtures/data.json"), "{}\n").unwrap();
    commit_all(root, "a new top-level directory");
    let unknown = prepared_for(root, &env, &narrowed);
    assert_eq!(unknown.scope(), "tree");
    assert!(unknown.components.read_set.is_none());
    assert_ne!(unknown.key, base.key);
    assert_eq!(lookup(&unknown, &env).status, Status::Miss);
    fs::write(root.join("fixtures/data.json"), "{\"a\":1}\n").unwrap();
    commit_all(root, "edit the new directory");
    let edited = prepared_for(root, &env, &narrowed);
    assert_ne!(
        edited.key, unknown.key,
        "the new entry is keyed, not ignored"
    );
}

#[test]
fn unmeasured_checks_keep_the_whole_tree_key() {
    let fixture = narrow_fixture("narrow-unmeasured");
    let root = fixture.path();
    let env = environment();
    let commit_id = commit(root, None, &env).unwrap();
    let whole = tree_digest(root, &commit_id).unwrap();

    // No inputs declared.
    let plain = prepared_for(root, &env, &check());
    // Inputs declared without measure-inputs provenance (a guess, or a list from before).
    let mut guessed = check();
    guessed.cache_inputs = Some(vec!["src/**".into()]);
    let guess = prepared_for(root, &env, &guessed);
    // Inputs measured for a nix check, which keys every file anyway.
    let mut nix = measured(root, &env);
    nix.kind = "nix".into();
    for entry in [&plain, &guess] {
        assert_eq!(entry.scope(), "tree");
        assert_eq!(
            entry.components.tree, whole,
            "the tree digest is the whole tree"
        );
        assert!(entry.components.read_set.is_none());
        let bytes = String::from_utf8(entry.components.canonical_bytes().unwrap()).unwrap();
        assert!(bytes.starts_with(&format!("{{\"schema\":{SCHEMA},\"tree\":\"{whole}\"")));
        assert!(!bytes.contains("read_set"), "{bytes}");
    }

    // An edit outside the declared inputs changes an unmeasured check's key: it keys everything.
    fs::write(root.join("README.md"), "# readme, revised\n").unwrap();
    commit_all(root, "docs only");
    assert_ne!(prepared_for(root, &env, &check()).key, plain.key);
    assert_ne!(prepared_for(root, &env, &guessed).key, guess.key);
}

#[test]
fn the_key_schema_and_a_golden_key_are_pinned() {
    assert_eq!(SCHEMA, 3);
    let whole = KeyComponents {
        schema: SCHEMA,
        tree: "1".repeat(64),
        git_dependencies: BTreeMap::new(),
        toolchain: BTreeMap::from([("sh".to_owned(), "2".repeat(64))]),
        profile: "3".repeat(64),
        epoch: crate::cached::VERDICT_EPOCH,
        check: "verify".into(),
        check_identity: "4".repeat(64),
        read_set: None,
    };
    let bytes = String::from_utf8(whole.canonical_bytes().unwrap()).unwrap();
    assert_eq!(
        bytes,
        format!(
            "{{\"schema\":3,\"tree\":\"{}\",\"git_dependencies\":{{}},\"toolchain\":{{\"sh\":\"{}\"}},\"profile\":\"{}\",\"epoch\":{},\"check\":\"verify\",\"check_identity\":\"{}\"}}",
            "1".repeat(64),
            "2".repeat(64),
            "3".repeat(64),
            crate::cached::VERDICT_EPOCH,
            "4".repeat(64),
        )
    );
    let mut narrowed = whole.clone();
    narrowed.read_set = Some(crate::narrowing::ReadSetKey {
        inputs: "5".repeat(64),
        layout: "6".repeat(64),
        commands: "7".repeat(64),
        root_listed: false,
        names: "8".repeat(64),
        proof: crate::narrowing::PROOF.to_owned(),
    });
    assert_ne!(narrowed.key_hex().unwrap(), whole.key_hex().unwrap());
    let narrowed_bytes = String::from_utf8(narrowed.canonical_bytes().unwrap()).unwrap();
    assert!(narrowed_bytes.starts_with(&bytes[..bytes.len() - 1]));
    assert!(narrowed_bytes.ends_with(&format!(
        ",\"read_set\":{{\"inputs\":\"{}\",\"layout\":\"{}\",\"commands\":\"{}\",\"proof\":\"{}\",\"names\":\"{}\"}}}}",
        "5".repeat(64),
        "6".repeat(64),
        "7".repeat(64),
        crate::narrowing::PROOF,
        "8".repeat(64),
    )));
}

#[test]
fn a_narrowed_record_round_trips_and_a_malformed_read_set_is_refused() {
    let fixture = narrow_fixture("narrow-record");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let directory = store.path().join(STORE_DIR);
    let first = prepared_for(root, &env, &measured(root, &env));
    assert_eq!(first.scope(), "read-set");
    let record = record_for(&first);
    write_record(&directory, &record).unwrap();
    assert_eq!(
        read_record(&directory, &first.key).unwrap().unwrap(),
        record
    );

    let mut broken = first.components.clone();
    broken.read_set.as_mut().unwrap().layout = "not-a-digest".into();
    assert!(broken.validate().is_err());
    // A record of the previous key schema is refused, never read as a pass.
    let mut old = record.clone();
    old.schema = 2;
    old.components.schema = 2;
    assert!(old.validate(&old.key.clone()).is_err());
}

#[test]
fn a_docs_only_commit_skips_a_measured_check_in_a_cached_run_from_its_manifest() {
    let fixture = narrow_fixture("narrow-run");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let mut env = store_environment(store.path());
    env.insert("CI".into(), "true".into());
    let tool = Tool {
        sha256: "c".repeat(64),
        source_revision: "a".repeat(40),
    };
    let channel_path = store.path().join("channel.json");
    channel(&channel_path, &tool.sha256);
    env.insert(
        "CCID_CHANNEL_FILE".into(),
        channel_path.as_os_str().to_owned(),
    );

    // The manifest as `ccid measure-inputs` leaves it: inputs and provenance on the check.
    let mut declared = check();
    declared.commands = vec![vec![
        "sh".into(),
        "-c".into(),
        "echo ran >> .ccid/counter".into(),
    ]];
    declared.cache_inputs = Some(vec!["src/**".into(), "Cargo.toml".into(), ".ci/**".into()]);
    let globs = declared.cache_inputs.clone().unwrap();
    let mut provenance = measured_provenance(root, &declared, &globs, false).unwrap();
    provenance.tool = "a".repeat(40);
    fs::write(
        root.join(".ci/ccid.toml"),
        format!(
            "schema = 1\nproject = 'narrow-run'\n[checks.verify]\nkind = 'commands'\n\
             commands = [['sh', '-c', 'echo ran >> .ccid/counter']]\n\
             cache_tools = [['sh', '--version']]\n\
             cache_inputs = ['src/**', 'Cargo.toml', '.ci/**']\n\
             cache_inputs_measured = {{ tool = '{}', commands = '{}', inputs = '{}', layout = '{}', date = '{}' }}\n",
            provenance.tool,
            provenance.commands,
            provenance.inputs,
            provenance.layout,
            provenance.date,
        ),
    )
    .unwrap();
    commit_all(root, "measured manifest");
    let (parsed, _) = crate::load_manifest(root, Path::new(".ci/ccid.toml")).unwrap();
    declared.cache_inputs_measured = Some(provenance);
    assert_eq!(
        parsed.checks["verify"].cache_inputs_measured,
        declared.cache_inputs_measured
    );

    // The producer recorded a pass on this commit.
    let first = prepared_for(root, &env, &parsed.checks["verify"]);
    assert_eq!(first.scope(), "read-set");
    write_record(
        &store.path().join(STORE_DIR),
        &Record {
            tool,
            ..record_for(&first)
        },
    )
    .unwrap();

    // The next commit changes only documentation: the cached run answers from the store.
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(root, "docs only");
    crate::cached::run_cached_with_environment(
        root,
        Path::new(".ci/ccid.toml"),
        &["verify".to_owned()],
        false,
        false,
        false,
        env.clone(),
    )
    .unwrap();
    assert!(
        !root.join(".ccid/counter").exists(),
        "the check must not run for a commit outside its read-set"
    );
    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(".ccid/cache-metrics.json")).unwrap()).unwrap();
    assert_eq!(metrics["checks"][0]["status"], "cached");
    assert_eq!(metrics["checks"][0]["computed"], 0);
}

// ---- the proof a narrowed verdict carries from the run that stored it ----

fn lane() -> Producer {
    Producer {
        kind: ProducerKind::Lane,
        identity: None,
    }
}

#[test]
fn a_narrowed_key_names_its_proof_and_only_that_proof() {
    let fixture = narrow_fixture("proof-key");
    let root = fixture.path();
    let env = environment();
    let first = prepared_for(root, &env, &measured(root, &env));
    let read_set = first.components.read_set.clone().unwrap();
    assert_eq!(read_set.proof, crate::narrowing::PROOF);
    let mut other = first.components.clone();
    other.read_set.as_mut().unwrap().proof = "unproven".into();
    assert!(other.validate().is_err(), "an unknown proof names no key");
    other.read_set.as_mut().unwrap().proof = String::new();
    assert!(other.validate().is_err());
}

#[test]
fn a_record_must_carry_the_proof_its_key_names() {
    let fixture = narrow_fixture("proof-record");
    let root = fixture.path();
    let env = environment();
    let first = prepared_for(root, &env, &measured(root, &env));
    let good = record_for(&first);
    good.validate(&good.key).unwrap();
    // A narrowed verdict without a proof is refused: no run ever showed the read-set suffices.
    let mut bare = good.clone();
    bare.proof = None;
    assert!(bare.validate(&bare.key).is_err());
    // So is a proof of another method, an empty one, or one claiming more files than the tree.
    let mut foreign = good.clone();
    foreign.proof.as_mut().unwrap().method = "trace".into();
    assert!(foreign.validate(&foreign.key).is_err());
    let mut empty = good.clone();
    empty.proof.as_mut().unwrap().files = 0;
    assert!(empty.validate(&empty.key).is_err());
    let mut inflated = good.clone();
    inflated.proof.as_mut().unwrap().files = inflated.proof.as_ref().unwrap().of + 1;
    assert!(inflated.validate(&inflated.key).is_err());
    // A whole-tree verdict claims no proof.
    let whole = first.whole_tree().unwrap();
    let mut claimed = record_for(&whole);
    claimed.proof = good.proof.clone();
    assert!(claimed.validate(&claimed.key).is_err());
    let honest = record_for(&whole);
    assert!(honest.proof.is_none());
    honest.validate(&honest.key).unwrap();
}

#[test]
fn the_whole_tree_variant_is_the_same_check_keyed_on_every_file() {
    let fixture = narrow_fixture("proof-whole");
    let root = fixture.path();
    let env = environment();
    let narrowed = prepared_for(root, &env, &measured(root, &env));
    let whole = narrowed.whole_tree().unwrap();
    assert!(narrowed.is_narrowed() && !whole.is_narrowed());
    assert_eq!(whole.scope(), "tree");
    assert!(whole.components.read_set.is_none());
    assert_ne!(whole.key, narrowed.key);
    // It moves with a file outside the read-set; the narrowed key does not.
    fs::write(root.join("README.md"), "# readme, revised\n").unwrap();
    commit_all(root, "readme");
    let later = prepared_for(root, &env, &measured(root, &env));
    assert_eq!(later.key, narrowed.key);
    assert_ne!(later.whole_tree().unwrap().key, whole.key);
}

#[test]
fn a_narrowed_lookup_asks_the_whole_tree_key_second() {
    let fixture = narrow_fixture("proof-chain");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let directory = store.path().join(STORE_DIR);
    let narrowed = prepared_for(root, &env, &measured(root, &env));
    let (lookup, answered) = lookup_chain(&narrowed, &env, false);
    assert_eq!(lookup.status, Status::Miss);
    assert!(answered.is_none());
    // A run that could not prove the read-set stored its pass under the whole-tree key.
    let whole = narrowed.whole_tree().unwrap();
    write_record(&directory, &record_for(&whole)).unwrap();
    let (lookup, answered) = lookup_chain(&narrowed, &env, false);
    assert_eq!(lookup.status, Status::Hit);
    assert_eq!(answered.unwrap().key, whole.key);
    // A docs-only commit moves the whole tree: that pass no longer answers.
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(root, "docs");
    let next = prepared_for(root, &env, &measured(root, &env));
    assert_eq!(lookup_chain(&next, &env, false).0.status, Status::Miss);
    // The narrowed pass answers first.
    write_record(&directory, &record_for(&next)).unwrap();
    let (lookup, answered) = lookup_chain(&next, &env, false);
    assert_eq!(lookup.status, Status::Hit);
    assert!(answered.is_none());
}

#[cfg(unix)]
#[test]
fn the_proving_copy_keeps_the_read_set_and_fills_every_other_file_with_placeholders() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = narrow_fixture("proof-copy");
    let root = fixture.path();
    let env = environment();
    ccidl::testkit::write_program(&root.join("docs/run.sh"), "#!/bin/sh\n");
    fs::create_dir_all(root.join("docs/.github")).unwrap();
    fs::write(root.join("docs/.gitignore"), "*.tmp\n").unwrap();
    commit_all(root, "more docs");
    let entry = prepared_for(root, &env, &measured(root, &env));
    assert!(entry.is_narrowed());
    let copy = entry.proving_copy().unwrap();
    let dir = copy.path();
    // The read-set, the manifest, the locks and git's own plumbing keep their bytes.
    for kept in [
        "src/lib.rs",
        "Cargo.toml",
        "Cargo.lock",
        ".ci/ccid.toml",
        ".gitignore",
        "docs/.gitignore",
    ] {
        assert_eq!(
            fs::read(dir.join(kept)).unwrap(),
            fs::read(root.join(kept)).unwrap(),
            "{kept}"
        );
    }
    // Everything else is there, with the original mode, and unreadable as content.
    for outside in ["docs/guide.md", "README.md", "docs/run.sh"] {
        assert_eq!(
            fs::read(dir.join(outside)).unwrap(),
            crate::narrowing::PLACEHOLDER,
            "{outside}"
        );
        assert_eq!(
            fs::metadata(dir.join(outside))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            fs::metadata(root.join(outside))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            "{outside}"
        );
    }
    assert!(String::from_utf8(crate::narrowing::PLACEHOLDER.to_vec()).is_err());
    // A file that is not in the tree stays missing, and generated state is not copied.
    assert!(!dir.join("docs/optional.md").exists());
    assert!(!dir.join("target").exists());
    // The copy is a repository of its own, committed and clean.
    assert!(is_hex(&git_text(dir, &["rev-parse", "HEAD"]), 40));
    assert!(git_text(dir, &["status", "--porcelain"]).is_empty());
    let (files, of) = entry.read_set_size().unwrap();
    assert_eq!(
        copy.files + copy.left_out.len() as u64,
        entry.tree_entries.len() as u64
    );
    assert!(copy.files >= files && copy.left_out.len() >= 3);
    assert!(files < of);
}

#[test]
fn a_proven_run_stores_the_narrowed_key_an_unproven_one_the_whole_tree_and_a_hit_nothing() {
    let fixture = narrow_fixture("proof-record-success");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let directory = store.path().join(STORE_DIR);
    let entry = prepared_for(root, &env, &measured(root, &env));
    let whole = entry.whole_tree().unwrap();
    let stored = |key: &str| read_record(&directory, key).unwrap();

    // The check did not run (a store hit): no run proved anything about this tree.
    record_success(
        std::slice::from_ref(&entry),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &lane(),
        0,
        &env,
    )
    .unwrap();
    assert!(stored(&entry.key).is_none() && stored(&whole.key).is_none());

    // It ran in the proving copy and passed: the narrowed key, with the proof of that run.
    let proven = BTreeMap::from([("verify".to_owned(), true)]);
    record_success(
        std::slice::from_ref(&entry),
        &BTreeSet::new(),
        &proven,
        &lane(),
        0,
        &env,
    )
    .unwrap();
    let record = stored(&entry.key).expect("the narrowed pass");
    let (files, of) = entry.read_set_size().unwrap();
    assert_eq!(
        record.proof,
        Some(Proof {
            method: crate::narrowing::PROOF.to_owned(),
            files,
            of,
        })
    );
    assert!(stored(&whole.key).is_none(), "a proven run stores one key");

    // It could not be proven and ran on the whole tree: the whole-tree key, and no proof.
    let other = tempfile::tempdir().unwrap();
    let other_env = store_environment(other.path());
    let entry = prepared_for(root, &other_env, &measured(root, &other_env));
    let unproven = BTreeMap::from([("verify".to_owned(), false)]);
    record_success(
        std::slice::from_ref(&entry),
        &BTreeSet::new(),
        &unproven,
        &lane(),
        0,
        &other_env,
    )
    .unwrap();
    let directory = other.path().join(STORE_DIR);
    assert!(read_record(&directory, &entry.key).unwrap().is_none());
    let record = read_record(&directory, &whole.key)
        .unwrap()
        .expect("the whole-tree pass");
    assert!(record.proof.is_none() && record.components.read_set.is_none());
}

#[test]
fn a_proven_run_that_moved_a_file_outside_the_read_set_stores_nothing() {
    let fixture = narrow_fixture("proof-moved");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let env = store_environment(store.path());
    let entry = prepared_for(root, &env, &measured(root, &env));
    // The check wrote beside its inputs: the narrowed digest did not move, the whole tree did.
    fs::write(root.join("docs/guide.md"), "# written by the check\n").unwrap();
    let proven = BTreeMap::from([("verify".to_owned(), true)]);
    record_success(
        std::slice::from_ref(&entry),
        &BTreeSet::new(),
        &proven,
        &lane(),
        0,
        &env,
    )
    .unwrap();
    let directory = store.path().join(STORE_DIR);
    assert!(read_record(&directory, &entry.key).unwrap().is_none());
}

/// What the stubs add to the receipt, as `ccid check` does: the skipped tests are those of the file `skipped` beside
/// the stubs, none when there is no such file.
#[cfg(unix)]
const RECEIPT_LINE: &str = r#"[ -z "$CCID_RECEIPT" ] || printf '{"event":"check-success","check":"verify","skips":{"known":true,"skipped":[%s]}}\n' "$(cat "$(dirname "$(command -v ccid)")/skipped" 2>/dev/null)" >> "$CCID_RECEIPT""#;

/// What a proving run says to its watcher (`proof_watch`): where it runs, and that it has ended.
#[cfg(unix)]
const ANNOUNCE: &str = r#"w=$CCID_PROOF_WATCH; unset CCID_PROOF_WATCH
  if [ -n "$w" ]; then
    printf '%s' "$PWD" >"$w/part" && mv "$w/part" "$w/ready"
    while [ ! -e "$w/armed" ]; do sleep 0.01; done
    [ ! -s "$w/armed" ] || exit 1
  fi"#;
#[cfg(unix)]
const END: &str = r#"[ -z "$w" ] || : >"$w/ended""#;

/// A `ccid` on PATH for the executor's nested call: it names this build's revision and runs the
/// check's script, from the working directory the executor chose (the checkout or a proving copy).
#[cfg(unix)]
fn stub_ccid(directory: &Path) {
    let path = directory.join("ccid");
    ccidl::testkit::write_program(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n  source-revision) printf '%s' '{SOURCE_REVISION}' ;;\n  check) {ANNOUNCE}; sh .ci/check.sh || exit $?; {RECEIPT_LINE}; {END} ;;\n  *) exit 2 ;;\nesac\n"
        ),
    );
}

/// A `strace` on PATH for the traced run. It is no tracer: it runs the check's script itself and
/// writes the trace of what the test says the check read (`strace-reads`, one path per line;
/// `LISTROOT` lists the repository root). `strace-mode` is `ok`, `broken` (the tracer cannot run
/// here), or `red` (whatever runs under it fails). Every traced check run leaves a line in
/// `strace-traced`, every call its arguments in
/// `strace-log`. The probe (`... -- true`) succeeds in the `ok` mode and leaves no trace line.
#[cfg(unix)]
fn stub_strace(directory: &Path) {
    fs::create_dir_all(directory).unwrap();
    let path = directory.join("strace");
    ccidl::testkit::write_program(
        &path,
        r#"#!/bin/sh
here=$(dirname "$0")
mode=$(cat "$here/strace-mode" 2>/dev/null || echo broken)
echo "$*" >> "$here/strace-log"
prefix=
while [ $# -gt 0 ]; do
  case "$1" in
    -o) prefix=$2; shift 2 ;;
    --) shift; break ;;
    *) shift ;;
  esac
done
if [ "$mode" = broken ]; then
  echo "strace: ptrace(PTRACE_TRACEME): Operation not permitted" >&2
  exit 1
fi
if [ "$1" = true ]; then
  exit 0
fi
echo traced >> "$here/strace-traced"
[ "$mode" != red ] || exit 23
env > "$here/strace-env"
sh .ci/check.sh
code=$?
[ $code -ne 0 ] || RECEIPT_LINE
root=$(pwd)
stage=$(cat "$here/strace-stage" 2>/dev/null || echo /nonexistent/stage)
{
  printf 'execve("/bin/sh", ["sh", ".ci/check.sh"], ["PATH=/usr/bin", "CCID_TARGET_LOCK_HELD=%s"]) = 0\n' "$stage"
  while read -r name; do
    if [ "$name" = LISTROOT ]; then
      printf 'getdents64(3<%s>, 0x7f0000 /* 3 entries */, 32768) = 80\n' "$root"
    elif [ -n "$name" ]; then
      case "$name" in /*) file=$name ;; *) file=$root/$name ;; esac
      printf 'openat(AT_FDCWD<%s>, "%s", O_RDONLY) = 3<%s>\n' "$root" "$name" "$file"
    fi
  done < "$here/strace-reads"
} > "$prefix.4242"
exit $code
"#
        .replace("RECEIPT_LINE", &format!("{{ {RECEIPT_LINE}; }}")),
    );
}

#[cfg(unix)]
fn proof_run(root: &Path, env: &Environment) -> crate::Result<()> {
    crate::cached::run_cached_with_environment(
        root,
        Path::new(".ci/ccid.toml"),
        &["verify".to_owned()],
        false,
        false,
        false,
        env.clone(),
    )
}

/// A repository whose `verify` check carries the provenance `ccid measure-inputs` prints for a
/// script that reads only `src/lib.rs`, a store, and a PATH whose `ccid` runs the script.
#[cfg(unix)]
struct ProofRun {
    fixture: tempfile::TempDir,
    scratch: tempfile::TempDir,
    env: Environment,
    counter: std::path::PathBuf,
    checks: BTreeMap<String, crate::Check>,
}

#[cfg(unix)]
impl ProofRun {
    fn new(name: &str) -> Self {
        Self::declaring(name, &[])
    }

    fn declaring(name: &str, cache_env: &[&str]) -> Self {
        let fixture = narrow_fixture(name);
        let root = fixture.path();
        let scratch = tempfile::tempdir().unwrap();
        let store = scratch.path().join("store");
        fs::create_dir_all(&store).unwrap();
        let counter = scratch.path().join("counter");
        stub_ccid(&scratch.path().join("bin"));
        stub_strace(&scratch.path().join("bin"));
        // Measurements made by this build name a released revision (a local build reports
        // `unversioned`, which no key narrows on).
        crate::narrowing::test_revision::set(Some(&"a".repeat(40)));
        let mut env = store_environment(&store);
        // The suite itself may run inside a `ccid check`, whose marker a traced run refuses.
        env.remove(OsStr::new("CCID_TARGET_LOCK_HELD"));
        env.insert("CI".into(), "true".into());
        // A runner has a `moon` on its PATH, and a whole-tree run would go through it: in a
        // fixture without a moon workspace that fails where the tests expect the plain run.
        let path = std::env::join_paths(
            std::iter::once(scratch.path().join("bin")).chain(
                std::env::split_paths(&env.get(OsStr::new("PATH")).cloned().unwrap_or_default())
                    .filter(|directory| !directory.join("moon").exists()),
            ),
        )
        .unwrap();
        env.insert("PATH".into(), path);
        let channel_file = scratch.path().join("channel.json");
        channel_of_this_binary(&channel_file);
        env.insert(
            "CCID_CHANNEL_FILE".into(),
            channel_file.as_os_str().to_owned(),
        );
        fs::write(root.join(".ci/check.sh"), script("true")).unwrap();
        let mut declared = check();
        declared.commands = vec![vec!["sh".into(), ".ci/check.sh".into()]];
        declared.cache_inputs = Some(vec!["src/**".into(), "Cargo.toml".into(), ".ci/**".into()]);
        declared.cache_env = cache_env.iter().map(|&name| name.into()).collect();
        let globs = declared.cache_inputs.clone().unwrap();
        let mut provenance = measured_provenance(root, &declared, &globs, false).unwrap();
        provenance.tool = "a".repeat(40);
        fs::write(
            root.join(".ci/ccid.toml"),
            format!(
                "schema = 1\nproject = 'proof-run'\n[checks.verify]\nkind = 'commands'\n\
                 commands = [['sh', '.ci/check.sh']]\ncache_tools = [['sh', '--version']]\n\
                 cache_env = {cache_env:?}\n\
                 cache_inputs = ['src/**', 'Cargo.toml', '.ci/**']\n\
                 cache_inputs_measured = {{ tool = '{}', commands = '{}', inputs = '{}', layout = '{}', date = '{}' }}\n",
                provenance.tool, provenance.commands, provenance.inputs, provenance.layout, provenance.date,
            ),
        )
        .unwrap();
        commit_all(root, "measured manifest and script");
        let (parsed, _) = crate::load_manifest(root, Path::new(".ci/ccid.toml")).unwrap();
        Self {
            fixture,
            scratch,
            env,
            counter,
            checks: parsed.checks,
        }
    }

    fn root(&self) -> &Path {
        self.fixture.path()
    }

    /// What the tracer stub does from now on: its mode, and the paths the check "read".
    fn tracer(&self, mode: &str, reads: &[&str]) {
        let bin = self.scratch.path().join("bin");
        fs::write(bin.join("strace-mode"), mode).unwrap();
        fs::write(
            bin.join("strace-reads"),
            reads
                .iter()
                .map(|path| format!("{path}\n"))
                .collect::<String>(),
        )
        .unwrap();
    }

    /// How many times the check ran under the tracer.
    fn traced(&self) -> usize {
        fs::read_to_string(self.scratch.path().join("bin/strace-traced"))
            .map_or(0, |text| text.lines().count())
    }

    /// The arguments of every call to the tracer stub.
    fn tracer_calls(&self) -> Vec<String> {
        fs::read_to_string(self.scratch.path().join("bin/strace-log"))
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn slot(&self) -> read_sets::Slot {
        self.narrowed().slot().expect("a narrowed key has a slot")
    }

    fn narrowed(&self) -> Prepared {
        prepared_for(self.root(), &self.env, &self.checks["verify"])
    }

    fn directory(&self) -> std::path::PathBuf {
        self.scratch.path().join("store").join(STORE_DIR)
    }

    fn runs(&self) -> usize {
        fs::read_to_string(&self.counter).map_or(0, |text| text.lines().count())
    }

    /// The proving runs of one invocation, as `ccid cached` makes them for a miss.
    fn prove(&self) -> crate::cached::Proofs {
        let executor: BTreeMap<String, cmnp::executor::Check> = self
            .checks
            .iter()
            .map(|(name, check)| (name.clone(), crate::cached::executor_check(check)))
            .collect();
        crate::cached::prove_runnable(
            self.root(),
            &mut [self.narrowed()],
            &["verify".to_owned()],
            &self.checks,
            &executor,
            "proof-run",
            ".ci/ccid.toml",
            &self.env,
        )
    }
}

#[cfg(unix)]
impl Drop for ProofRun {
    fn drop(&mut self) {
        crate::narrowing::test_revision::set(None);
    }
}

/// The check's script: it always reads `src/lib.rs`, then whatever else `reads` says.
#[cfg(unix)]
fn script(reads: &str) -> String {
    // The counter lies beside the stubs' directory, which is found through PATH: no variable may name it, because
    // a check running plain in its moon task's environment does not get one that points into a job's directory.
    format!(
        "echo ran >> \"$(dirname \"$(command -v ccid)\")/../counter\"\ncat src/lib.rs >/dev/null\n{reads}\n"
    )
}

#[cfg(unix)]
#[test]
fn a_check_that_passes_in_the_proving_copy_proves_its_read_set_and_one_that_fails_does_not() {
    let run = ProofRun::new("proof-direct");
    let root = run.root();

    // It reads only what the measurement saw: proven, it runs once, nothing is left for the
    // whole tree, and its receipt is in the checkout.
    let proofs = run.prove();
    assert_eq!(
        proofs.executed,
        BTreeMap::from([("verify".to_owned(), true)])
    );
    assert!(proofs.remaining.is_empty());
    assert_eq!(proofs.metrics.len(), 1);
    assert_eq!(proofs.metrics[0]["computed"], 1);
    assert_eq!(run.runs(), 1);
    assert!(root.join(".ccid/results/verify.jsonl").is_file());

    // It starts to read a file outside the read-set: the placeholder fails it in the copy, so it
    // is not proven, it is left for the whole-tree run, and no metrics line claims it computed.
    fs::write(
        root.join(".ci/check.sh"),
        script("grep -q '^# guide' docs/guide.md"),
    )
    .unwrap();
    commit_all(root, "the check reads docs");
    let proofs = run.prove();
    assert_eq!(
        proofs.executed,
        BTreeMap::from([("verify".to_owned(), false)])
    );
    assert_eq!(proofs.remaining, vec!["verify".to_owned()]);
    assert!(proofs.metrics.is_empty());
    assert_eq!(run.runs(), 2, "the proving attempt ran once more");

    // A check that fails on its merits fails the same way, and is left for the whole-tree run to
    // report: the proof never turns a failure into a pass.
    fs::write(root.join(".ci/check.sh"), script("false")).unwrap();
    commit_all(root, "a red check");
    let proofs = run.prove();
    assert_eq!(
        proofs.executed,
        BTreeMap::from([("verify".to_owned(), false)])
    );
}

/// The proving copy has a commit of its own, so its run is never told the one judged. A check that asks for a
/// commit id gets no verdict at all.
#[cfg(unix)]
#[test]
fn a_proving_run_is_not_told_the_commit_judged() {
    let mut run = ProofRun::new("copy-commit");
    fs::write(
        run.root().join(".ci/check.sh"),
        script("! env | grep -q \"^CI_.*$(printf SHA)=\""),
    )
    .unwrap();
    commit_all(run.root(), "the check looks at its environment");
    let head = commit(run.root(), None, &run.env).unwrap();
    run.env.insert("CI_COMMIT_SHA".into(), head.into());
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), 1, "proven in the copy, no second run");
    let record = read_record(&run.directory(), &run.narrowed().key).unwrap();
    assert!(record.is_some_and(|record| record.proof.is_some()));
}

/// A cache in front of the compiler opens files for its own keys, some of them every file of the repository.
/// Those are not the check's: neither the run that measures nor the one that proves gets one.
#[cfg(unix)]
#[test]
fn a_proving_run_and_a_traced_run_get_no_compile_cache() {
    let mut run = ProofRun::new("compile-cache");
    for name in crate::read_set::COMPILE_CACHES {
        run.env.insert(name.into(), "/nonexistent/cache".into());
    }
    run.tracer("ok", &["src/lib.rs", "docs/guide.md"]);
    let without = "! env | grep /nonexistent/cache";
    fs::write(run.root().join(".ci/check.sh"), script(without)).unwrap();
    commit_all(run.root(), "the check looks at its environment");
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), 1, "proven in the copy, no second run");

    let edit = |more: &str| {
        fs::write(run.root().join(".ci/check.sh"), script(more)).unwrap();
        commit_all(run.root(), "the check is edited");
        proof_run(run.root(), &run.env).unwrap();
    };
    edit("grep -q '^# guide' docs/guide.md");
    edit(&format!("{without}; test $? = 0"));
    assert_eq!(run.traced(), 1);
    let traced = fs::read_to_string(run.scratch.path().join("bin/strace-env")).unwrap();
    assert!(!traced.contains("/nonexistent/cache"), "{traced}");
}

/// A cached run gets the declared variables only, so its pass holds wherever they are the same. The proving
/// run and the traced run leave a verdict too: a variable that only this machine has makes neither green.
#[cfg(unix)]
#[test]
fn a_variable_that_is_not_declared_makes_no_run_green_that_leaves_a_verdict() {
    let mut run = ProofRun::new("undeclared");
    run.env.insert("CI_ONLY_HERE".into(), "1".into());
    run.tracer("ok", &["src/lib.rs", "docs/guide.md"]);
    let edit = |more: &str| {
        fs::write(run.root().join(".ci/check.sh"), script(more)).unwrap();
        commit_all(run.root(), "the check is edited");
    };
    let needs_it = "[ -n \"$CI_ONLY_HERE\" ]";
    edit(needs_it);
    assert!(proof_run(run.root(), &run.env).is_err(), "proving run");

    edit("grep -q '^# guide' docs/guide.md");
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 0);
    edit(needs_it);
    assert!(proof_run(run.root(), &run.env).is_err(), "traced run");
    assert_eq!(run.traced(), 1);
}

/// A compiler wrapper that the check declares can be a lint, and its value is in the key. The proving run and
/// the traced run go without one, so while it is set neither is made: both would be green where the check is red.
#[cfg(unix)]
#[test]
fn a_check_that_declares_a_compiler_wrapper_runs_on_the_whole_tree_while_it_is_set() {
    let mut run = ProofRun::declaring("declared-wrapper", &["RUSTC_WRAPPER"]);
    run.tracer("ok", &["src/lib.rs", "docs/guide.md"]);
    let edit = |run: &ProofRun, more: &str| {
        fs::write(run.root().join(".ci/check.sh"), script(more)).unwrap();
        commit_all(run.root(), "the check is edited");
        proof_run(run.root(), &run.env)
    };
    let proven = |run: &ProofRun| {
        read_record(&run.directory(), &run.narrowed().key)
            .unwrap()
            .is_some()
    };
    run.env.insert("RUSTC_WRAPPER".into(), "/a/lint".into());
    let refuses = "[ -z \"$RUSTC_WRAPPER\" ]";
    assert!(edit(&run, refuses).is_err(), "proving run");
    edit(&run, "true").unwrap();
    assert!(!proven(&run));

    run.env.remove(OsStr::new("RUSTC_WRAPPER"));
    edit(&run, "true # not set").unwrap();
    assert!(proven(&run));
    edit(&run, "grep -q '^# guide' docs/guide.md").unwrap();
    run.env.insert("RUSTC_WRAPPER".into(), "/a/lint".into());
    assert!(edit(&run, refuses).is_err(), "traced run");
    assert_eq!(run.traced(), 0);
}

/// Taking `RUSTC_WRAPPER` out of the environment does not switch off a cache that Cargo's configuration names.
#[cfg(unix)]
#[test]
fn a_compiler_wrapper_in_cargos_configuration_is_no_proving_run() {
    let mut run = ProofRun::new("configured-wrapper");
    let home = run.scratch.path().join("cargo-home");
    fs::create_dir(&home).unwrap();
    run.env.insert("CARGO_HOME".into(), home.clone().into());
    // On a runner it would come before CARGO_HOME.
    run.env.remove(OsStr::new("CCID_CARGO_HOME"));
    let configured = "[build]\nrustc-wrapper = \"cache\"\n";
    let proven = |run: &ProofRun| {
        proof_run(run.root(), &run.env).unwrap();
        read_record(&run.directory(), &run.narrowed().key)
            .unwrap()
            .is_some()
    };
    fs::write(home.join("more.toml"), configured).unwrap();
    fs::write(home.join("config.toml"), "include = [\"more.toml\"]\n").unwrap();
    assert!(!proven(&run));
    fs::write(home.join("more.toml"), "[net]\nretry = 3\n").unwrap();
    fs::write(run.root().join("src/lib.rs"), "// edited\n").unwrap();
    commit_all(run.root(), "edited");
    assert!(proven(&run));
}

#[cfg(unix)]
#[test]
fn a_missed_narrowed_check_is_proven_in_a_copy_and_only_then_skipped_for_unrelated_commits() {
    let run = ProofRun::new("proof-run");
    let root = run.root();
    let directory = run.directory();

    // A miss: the check runs once, in the proving copy, and its pass is stored with the proof.
    proof_run(root, &run.env).unwrap();
    assert_eq!(run.runs(), 1);
    let first = run.narrowed();
    assert_eq!(first.scope(), "read-set");
    let record = read_record(&directory, &first.key)
        .unwrap()
        .expect("the narrowed pass");
    assert_eq!(
        record.proof.as_ref().map(|p| p.method.as_str()),
        Some(crate::narrowing::PROOF)
    );
    assert!(
        root.join(".ccid/results/verify.jsonl").is_file(),
        "the receipt reaches the checkout"
    );

    // A commit outside the read-set: answered from the store, nothing runs.
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(root, "docs only");
    proof_run(root, &run.env).unwrap();
    assert_eq!(run.runs(), 1, "a docs-only commit must not rerun the check");

    // The check starts to read a file the measurement never saw. The script is under .ci/, so the
    // key moves and the check reruns; in the proving copy that file holds placeholder bytes, the
    // check fails there, and no narrowed verdict is stored for the new tree.
    fs::write(
        root.join(".ci/check.sh"),
        script("grep -q '^# guide' docs/guide.md"),
    )
    .unwrap();
    commit_all(root, "the check reads docs");
    let stale = run.narrowed();
    assert_ne!(stale.key, first.key);
    proof_run(root, &run.env).unwrap();
    assert_eq!(
        run.runs(),
        3,
        "the proving attempt and the whole-tree run both ran"
    );
    assert!(
        read_record(&directory, &stale.key).unwrap().is_none(),
        "an unproven read-set never leaves a narrowed verdict"
    );

    // Because nothing was stored under the narrowed key, the file the check really reads cannot be
    // changed behind a stale verdict: a commit that touches only it reruns the check.
    fs::write(root.join("docs/guide.md"), "# guide, revised again\n").unwrap();
    commit_all(root, "docs only, but now read");
    proof_run(root, &run.env).unwrap();
    assert!(
        run.runs() > 3,
        "the file the check reads moved: it must rerun"
    );
}

/// A check that reads the names git tracks (`git ls-files`) opens no file for them: its read-set
/// says nothing about a new name.
#[cfg(unix)]
#[test]
fn a_new_name_outside_the_read_set_reruns_the_check() {
    let run = ProofRun::new("names");
    let root = run.root();
    let rule = "if git ls-files | grep -q '[.]orig$'; then echo forbidden; exit 1; fi";
    fs::write(root.join(".ci/check.sh"), script(rule)).unwrap();
    commit_all(root, "names that end in .orig are refused");
    proof_run(root, &run.env).unwrap();
    assert_eq!(run.runs(), 1);

    // Content outside the read-set is still no reason to run.
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(root, "docs only");
    proof_run(root, &run.env).unwrap();
    assert_eq!(run.runs(), 1);

    // A refused name two folders deep: the check runs and fails.
    fs::create_dir_all(root.join("docs/deep")).unwrap();
    fs::write(root.join("docs/deep/page.md.orig"), "page\n").unwrap();
    commit_all(root, "a left-over");
    proof_run(root, &run.env).expect_err("the refused name must not be skipped");
    // A good new name: it runs once more and passes.
    let runs = run.runs();
    git(root, &["mv", "docs/deep/page.md.orig", "docs/deep/page.md"]);
    commit_all(root, "a page");
    proof_run(root, &run.env).unwrap();
    assert_eq!(run.runs(), runs + 1, "a new name is an input");
}

/// A check that opened an object or a pack may have read any tracked file: its measured set is the
/// whole tree, which ends the staleness, so no later run is traced for it again.
#[cfg(unix)]
#[test]
fn a_check_that_reads_objects_is_keyed_on_the_whole_tree() {
    let run = ProofRun::new("objects-traced");
    go_stale(&run);
    run.tracer("ok", &["src/lib.rs", ".git/objects/pack/pack-1.pack"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
    assert_eq!(run.narrowed().scope(), "tree");
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
}

/// What git's objects hold is on no list, wherever the objects lie: in the
/// common directory of a worktree, behind a link, in a staged copy, or in a repository they are borrowed from.
#[cfg(unix)]
#[test]
fn a_trace_that_no_list_covers_is_the_whole_tree() {
    use crate::read_set::{trace_check, Trace, Traced};
    let run = ProofRun::new("uncovered");
    let bin = run.scratch.path().join("bin");
    let trace = |root: &Path, reads: &[&str]| {
        run.tracer("ok", reads);
        let scratch = tempfile::tempdir().unwrap();
        trace_check(&Trace {
            exe: &bin.join("ccid"),
            root,
            manifest: Path::new(".ci/ccid.toml"),
            check: "verify",
            environment: &run.env,
            strace: &bin.join("strace"),
            seccomp_bpf: true,
            depth: 1,
            outputs: &[],
            scratch: scratch.path(),
        })
        .unwrap()
    };
    let narrows = |root: &Path, read: &str| match trace(root, &["src/lib.rs", read]) {
        Traced::Measured {
            globs, whole_tree, ..
        } => {
            assert_eq!(globs.is_empty(), whole_tree.is_some(), "{read}");
            !globs.is_empty()
        }
        _ => panic!("{read}: not measured"),
    };
    let root = run.root().canonicalize().unwrap();
    let pack = |folder: &Path| {
        let pack = folder.join("objects/pack/pack-1.pack");
        pack.to_str().unwrap().to_owned()
    };
    assert!(narrows(&root, ".git/index"));
    // What a ring does is in no trace: every traced run is refused one.
    for call in run.tracer_calls() {
        assert!(
            call.contains("-e inject=io_uring_setup:error=ENOSYS"),
            "{call}"
        );
    }
    assert!(!narrows(&root, &pack(&root.join(".git"))));
    // The stage the tracer's stand-in names.
    assert!(!narrows(
        &root,
        &pack(Path::new("/nonexistent/stage/.ccid/source-v1/.git"))
    ));

    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = elsewhere.path().canonicalize().unwrap();
    let place = |name: &str| elsewhere.join(name);
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    git(
        &root,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            &text(&place("worktree")),
        ],
    );
    assert!(!narrows(&place("worktree"), &pack(&root.join(".git"))));

    git(
        &root,
        &[
            "clone",
            "--quiet",
            "--shared",
            &text(&root),
            &text(&place("shared")),
        ],
    );
    assert!(!narrows(&place("shared"), &pack(&root.join(".git"))));
    // Borrowed through another repository.
    git(
        &root,
        &[
            "clone",
            "--quiet",
            "--shared",
            &text(&place("shared")),
            &text(&place("twice")),
        ],
    );
    assert!(!narrows(&place("twice"), &pack(&root.join(".git"))));

    fs::rename(place("shared/.git"), place("store")).unwrap();
    std::os::unix::fs::symlink(place("store"), place("shared/.git")).unwrap();
    assert!(!narrows(&place("shared"), &pack(&place("store"))));

    // A staged copy below a link: the trace names the real place.
    let stage = place("stage/.ccid/source-v1/.git");
    fs::create_dir_all(&stage).unwrap();
    std::os::unix::fs::symlink(place("stage"), place("via")).unwrap();
    fs::write(bin.join("strace-stage"), text(&place("via"))).unwrap();
    assert!(!narrows(&root, &pack(&stage)));

    // Git does not say where its files are: nothing is known of the reads.
    fs::remove_file(place("shared/.git")).unwrap();
    fs::write(
        place("shared/.git"),
        "gitdir: /nonexistent
",
    )
    .unwrap();
    assert!(matches!(
        trace(&place("shared"), &["src/lib.rs"]),
        Traced::Unmeasured(_)
    ));
}

/// `git ls-files` in the proving copy names exactly the files of the commit, also those the ignore
/// rules cover and those the copy leaves out.
#[cfg(unix)]
#[test]
fn the_index_of_the_proving_copy_holds_the_names_of_the_commit() {
    let fixture = narrow_fixture("proof-names");
    let root = fixture.path();
    let env = environment();
    fs::write(root.join(".gitignore"), ".ccid/\ntarget/\n.moon/\n*.orig\n").unwrap();
    fs::write(root.join("docs/kept.orig"), "tracked although ignored\n").unwrap();
    fs::create_dir_all(root.join("docs/target")).unwrap();
    fs::write(root.join("docs/target/kept.txt"), "tracked\n").unwrap();
    git(
        root,
        &["add", "--force", "docs/kept.orig", "docs/target/kept.txt"],
    );
    let head = git_text(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},docs/module"),
        ],
    );
    fs::create_dir_all(root.join("docs/module")).unwrap();
    git(root, &["add", ".gitignore"]);
    git(root, &["commit", "--quiet", "-m", "names of every kind"]);
    let copy = prepared_for(root, &env, &measured(root, &env))
        .proving_copy()
        .unwrap();
    let names = |root: &Path| git_text(root, &["ls-files", "--format=%(objectmode) %(path)"]);
    assert_eq!(names(copy.path()), names(root));
}

/// What the commit tracks counts, whatever it is called: a tracked file in a folder with the name of a
/// build directory or of tool state is an input like any other, in the key and in the proving copy, and
/// git's own rule files, whose content the copy keeps, are in the key.
#[cfg(unix)]
#[test]
fn a_tracked_file_is_never_left_out_by_its_name() {
    let fixture = narrow_fixture("tracked-names");
    let root = fixture.path();
    let env = environment();
    let inside = ["src/target/mod.rs", "src/node_modules/index.js"];
    let outside = [
        "docs/target/page.md",
        "docs/.moon/page.md",
        "node_modules/kept/index.js",
        "moon.yml",
    ];
    let write = |path: &str, content: &str| {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
        git(root, &["add", "--force", path]);
    };
    for path in inside.iter().chain(&outside).chain(&["docs/.gitignore"]) {
        write(path, "fine\n");
    }
    git(root, &["commit", "--quiet", "-m", "tracked"]);
    let narrowed = measured(root, &env);
    let first = prepared_for(root, &env, &narrowed);
    assert_eq!(first.scope(), "read-set");

    let copy = first.proving_copy().unwrap();
    for path in inside {
        assert_eq!(fs::read(copy.path().join(path)).unwrap(), b"fine\n");
    }
    for path in outside {
        assert_eq!(
            fs::read(copy.path().join(path)).unwrap(),
            crate::narrowing::PLACEHOLDER,
            "{path}"
        );
    }

    let mut keys = BTreeSet::from([first.key.clone()]);
    for path in inside.iter().chain(&["docs/.gitignore"]) {
        write(path, "changed\n");
        git(root, &["commit", "--quiet", "-m", path]);
        assert!(
            keys.insert(prepared_for(root, &env, &narrowed).key),
            "{path}"
        );
    }
}

/// A name anywhere and a mode are part of the key.
#[test]
fn the_names_of_all_files_are_bound() {
    let entry = |path: &str, mode: &'static str| TreeEntry {
        path: path.to_owned(),
        mode,
        submodule: None,
    };
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir(folder.path().join("b")).unwrap();
    for file in ["a", "b/c", "b/d", "b/c.orig"] {
        fs::write(folder.path().join(file), "x").unwrap();
    }
    let names = |entries: &[TreeEntry]| names_digest(folder.path(), entries).unwrap();
    let bound = names(&[entry("a", "100644"), entry("b/c", "100644")]);
    for other in [
        &[entry("a", "100644")][..],
        &[entry("a", "100755"), entry("b/c", "100644")],
        &[entry("a", "100644"), entry("b/d", "100644")],
        &[
            entry("a", "100644"),
            entry("b/c", "100644"),
            entry("b/c.orig", "100644"),
        ],
    ] {
        assert_ne!(names(other), bound);
    }
}

/// A link is an input by where it points: a read-set names the files behind it and not always the link
/// itself (`link/**` does not select `link`), and a link on the way to a file is in none.
#[cfg(unix)]
#[test]
fn a_link_that_points_elsewhere_is_another_key() {
    use std::os::unix::fs::symlink;
    let fixture = narrow_fixture("links");
    let root = fixture.path();
    let env = environment();
    symlink("docs", root.join("link")).unwrap();
    symlink("docs", root.join("common")).unwrap();
    symlink("../common/guide.md", root.join("src/chain")).unwrap();
    commit_all(root, "links");
    let mut declared = check();
    let globs: Vec<String> = ["src/**", "link/**", "docs/**", "Cargo.toml", ".ci/**"]
        .map(str::to_owned)
        .to_vec();
    let mut provenance = measured_provenance(root, &declared, &globs, false).unwrap();
    provenance.tool = "a".repeat(40);
    declared.cache_inputs = Some(globs);
    declared.cache_inputs_measured = Some(provenance);
    let first = prepared_for(root, &env, &declared);
    assert_eq!(first.scope(), "read-set");
    for link in ["link", "common"] {
        fs::remove_file(root.join(link)).unwrap();
        symlink("src", root.join(link)).unwrap();
        commit_all(root, link);
        let moved = prepared_for(root, &env, &declared);
        assert_eq!(moved.scope(), "read-set");
        assert_ne!(moved.key, first.key, "{link}");
        git(root, &["revert", "--no-edit", "HEAD"]);
        assert_eq!(prepared_for(root, &env, &declared).key, first.key);
    }
}

/// The index shows the commit of a submodule, and a look at a file shows whether it is empty: both are in
/// the key, also outside the read-set.
#[test]
fn a_moved_submodule_and_an_emptied_file_are_other_keys() {
    let fixture = narrow_fixture("shown");
    let root = fixture.path();
    let env = environment();
    let pin = |commit: &str| {
        let entry = format!("160000,{commit},docs/module");
        git(root, &["update-index", "--add", "--cacheinfo", &entry]);
        git(root, &["commit", "--quiet", "-m", "pin"]);
    };
    fs::create_dir_all(root.join("docs/module")).unwrap();
    pin(&"1".repeat(40));
    let narrowed = measured(root, &env);
    let mut keys = BTreeSet::new();
    let mut ask = || {
        let prepared = prepared_for(root, &env, &narrowed);
        assert_eq!(prepared.scope(), "read-set");
        keys.insert(prepared.key)
    };
    assert!(ask());
    pin(&"2".repeat(40));
    assert!(ask(), "another commit of the submodule");
    fs::write(root.join("docs/guide.md"), "").unwrap();
    commit_all(root, "emptied");
    assert!(ask(), "an emptied file");
    fs::write(root.join("docs/guide.md"), "one\n").unwrap();
    commit_all(root, "a content");
    fs::write(root.join("docs/guide.md"), "two\n").unwrap();
    commit_all(root, "another content");
    assert!(!ask(), "back to a file that is not empty");
}

/// Whether a file is empty shows without opening it, by its size or by the id in the index. The key binds it
/// outside the read-set too, so an empty file is empty in the copy.
#[cfg(unix)]
#[test]
fn an_empty_file_is_empty_in_the_proving_copy() {
    let fixture = narrow_fixture("empty");
    let root = fixture.path();
    let env = environment();
    fs::write(root.join("docs/empty.md"), "").unwrap();
    commit_all(root, "an empty file");
    let copy = prepared_for(root, &env, &measured(root, &env))
        .proving_copy()
        .unwrap();
    let shown = |root: &Path| git_text(root, &["ls-files", "--stage", "docs/empty.md"]);
    assert_eq!(shown(copy.path()), shown(root));
    assert!(!copy.left_out.contains(&"docs/empty.md".to_owned()));
}

/// The copy holds no file of a submodule. Where the checkout does, a run in the copy proves nothing.
#[cfg(unix)]
#[test]
fn a_checked_out_submodule_is_not_proven_without_its_files() {
    let fixture = narrow_fixture("module-files");
    let root = fixture.path();
    let env = environment();
    let module = root.join("docs/module");
    fs::create_dir_all(&module).unwrap();
    git(&module, &["init", "--quiet"]);
    fs::write(module.join("page.md"), "page\n").unwrap();
    git(&module, &["add", "page.md"]);
    git(&module, &["commit", "--quiet", "-m", "page"]);
    git(root, &["add", "docs/module"]);
    git(root, &["commit", "--quiet", "-m", "module"]);
    let prepared = prepared_for(root, &env, &measured(root, &env));
    assert!(prepared.proving_copy().is_err());
    fs::remove_dir_all(&module).unwrap();
    fs::create_dir(&module).unwrap();
    assert!(prepared.proving_copy().is_ok());
}

/// A check that reads the files of a submodule finds none where it is not checked out. That is another key,
/// and a file there that the submodule's commit does not hold is in none.
#[cfg(unix)]
#[test]
fn a_submodule_counts_with_what_the_checkout_holds_of_it() {
    let fixture = narrow_fixture("module-state");
    let root = fixture.path();
    let env = environment();
    let module = root.join("docs/module");
    fs::create_dir_all(&module).unwrap();
    git(&module, &["init", "--quiet"]);
    fs::write(module.join("page.md"), "page\n").unwrap();
    git(&module, &["add", "page.md"]);
    git(&module, &["commit", "--quiet", "-m", "page"]);
    git(root, &["add", "docs/module"]);
    git(root, &["commit", "--quiet", "-m", "module"]);
    let narrowed = measured(root, &env);
    let mut whole = narrowed.clone();
    whole.cache_inputs = None;
    whole.cache_inputs_measured = None;
    let keys = || [&whole, &narrowed].map(|check| prepared_for(root, &env, check).key);
    let held = keys();
    let aside = tempfile::tempdir().unwrap();
    fs::rename(&module, aside.path().join("module")).unwrap();
    fs::create_dir(&module).unwrap();
    let bare = keys();
    assert_ne!(held[0], bare[0], "whole tree");
    assert_ne!(held[1], bare[1], "read-set");
    fs::remove_dir(&module).unwrap();
    fs::rename(aside.path().join("module"), &module).unwrap();
    assert_eq!(keys(), held);

    let refused = || {
        let commit = commit(root, None, &env).unwrap();
        prepare(root, "verify", &whole, &env, &commit, &[]).is_err()
    };
    assert!(!refused());
    fs::write(module.join("further.md"), "x\n").unwrap();
    assert!(refused());
}

/// The key binds the names of the commit. A lock whose content differs leaves them alone; one that was
/// added or removed without a commit does not, and gets no verdict.
#[test]
fn a_lock_added_or_removed_without_a_commit_gets_no_verdict() {
    let fixture = fixture("lock-names");
    let root = fixture.path();
    let env = environment();
    let head = commit(root, None, &env).unwrap();
    let ask = || prepare(root, "verify", &check(), &env, &head, &[]);
    let lock = fs::read_to_string(root.join("Cargo.lock")).unwrap();
    fs::write(root.join("Cargo.lock"), format!("{lock}\n")).unwrap();
    assert!(ask().is_ok());
    git(root, &["add", "Cargo.lock"]);
    assert!(ask().is_ok());
    git(root, &["checkout", "--quiet", "HEAD", "--", "Cargo.lock"]);

    fs::create_dir_all(root.join("tools")).unwrap();
    fs::write(root.join("tools/Cargo.lock"), &lock).unwrap();
    git(root, &["add", "tools/Cargo.lock"]);
    assert!(ask().is_err());
    git(root, &["rm", "--quiet", "--cached", "tools/Cargo.lock"]);
    fs::remove_file(root.join("tools/Cargo.lock")).unwrap();
    assert!(ask().is_ok());
    git(root, &["rm", "--quiet", "--cached", "Cargo.lock"]);
    assert!(ask().is_err());
}

#[test]
fn an_optional_file_the_measurement_probed_for_changes_the_key_when_it_appears() {
    let fixture = narrow_fixture("narrow-optional");
    let root = fixture.path();
    let env = environment();
    // The measurement looked for docs/optional.toml and did not find it: `ccid measure-inputs`
    // records such a probe as the path and everything below it.
    let mut declared = check();
    declared.cache_inputs = Some(vec![
        "src/**".into(),
        "Cargo.toml".into(),
        ".ci/**".into(),
        "docs/optional.toml".into(),
        "docs/optional.toml/**".into(),
    ]);
    let globs = declared.cache_inputs.clone().unwrap();
    let mut provenance = measured_provenance(root, &declared, &globs, false).unwrap();
    provenance.tool = "a".repeat(40);
    declared.cache_inputs_measured = Some(provenance);
    let absent = prepared_for(root, &env, &declared);
    assert_eq!(absent.scope(), "read-set");

    // Other documentation does not move the key.
    fs::write(root.join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(root, "guide");
    assert_eq!(prepared_for(root, &env, &declared).key, absent.key);

    // The probed file appears: the check would now find it, so the key moves (and stays narrowed).
    fs::write(root.join("docs/optional.toml"), "level = 1\n").unwrap();
    commit_all(root, "the optional file appears");
    let present = prepared_for(root, &env, &declared);
    assert_eq!(present.scope(), "read-set");
    assert_ne!(present.key, absent.key);
    fs::write(root.join("docs/optional.toml"), "level = 2\n").unwrap();
    commit_all(root, "and changes");
    assert_ne!(prepared_for(root, &env, &declared).key, present.key);
}

// ---- a stale read-set measures itself again, once (`read_sets`) ----

/// A commit inside the read-set: the check reruns.
#[cfg(unix)]
fn touch_source(root: &Path, revision: u32) {
    fs::write(
        root.join("src/lib.rs"),
        format!("pub fn value() -> u32 {{ {revision} }}\n"),
    )
    .unwrap();
    commit_all(root, &format!("source {revision}"));
}

/// The check starts to read `docs/guide.md`, a file the manifest's measurement never saw.
#[cfg(unix)]
fn start_reading_docs(root: &Path) {
    fs::write(
        root.join(".ci/check.sh"),
        script("grep -q '^# guide' docs/guide.md"),
    )
    .unwrap();
    commit_all(root, "the check reads docs");
}

/// A proven run, then a check that reads a file the measurement never saw: the proof fails, the
/// whole-tree run passes, and the store says the read-set is stale. Returns the number of runs.
#[cfg(unix)]
fn go_stale(run: &ProofRun) -> usize {
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(
        run.runs(),
        1,
        "the first miss ran once, in the proving copy"
    );
    assert!(run.slot().marker().is_none());
    start_reading_docs(run.root());
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), 3, "the failed proof and the whole-tree run");
    run.runs()
}

#[cfg(unix)]
#[test]
fn a_failed_proof_followed_by_a_pass_on_the_whole_tree_marks_the_read_set_stale() {
    let run = ProofRun::new("stale-marker");
    let before = run.narrowed();
    go_stale(&run);
    let stale = run.narrowed();
    let marker = run.slot().marker().expect("the staleness marker");
    assert_eq!(marker.state, read_sets::MarkerState::Stale);
    // It names the read-set that failed, the check definition, and the commit that found it.
    assert_eq!(Some(marker.stale_inputs.as_str()), stale.read_set_inputs());
    assert_eq!(stale.read_set_inputs(), before.read_set_inputs());
    assert_eq!(marker.since, git_text(run.root(), &["rev-parse", "HEAD"]));
    assert_eq!(
        marker.commands,
        stale.components.read_set.as_ref().unwrap().commands
    );
    assert_eq!(Some(marker.base.as_str()), stale.read_set_inputs());
    assert_eq!(marker.check, "verify");
    // Nothing measured yet, and nothing was stored under the narrowed key for the stale tree.
    assert!(run.slot().candidate(&run.env).is_none());
    assert!(read_record(&run.directory(), &stale.key).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn a_red_check_is_not_a_stale_read_set() {
    let run = ProofRun::new("stale-red");
    proof_run(run.root(), &run.env).unwrap();
    fs::write(run.root().join(".ci/check.sh"), script("false")).unwrap();
    commit_all(run.root(), "a red check");
    // The proof fails and so does the whole-tree run: no evidence that anything is stale.
    assert!(proof_run(run.root(), &run.env).is_err());
    assert!(run.slot().marker().is_none());
    assert_eq!(run.traced(), 0);
}

#[cfg(unix)]
#[test]
fn while_the_marker_is_set_the_proof_is_skipped_and_the_check_runs_once() {
    let run = ProofRun::new("stale-skip");
    let runs = go_stale(&run);
    // No tracer here: the run cannot measure, so it is the plain whole-tree run. The proof is
    // not attempted again (one run, not two), and the marker stays for a run that can measure.
    run.tracer("broken", &[]);
    for revision in 1..=3 {
        touch_source(run.root(), revision);
        proof_run(run.root(), &run.env).unwrap();
        assert_eq!(
            run.runs(),
            runs + revision as usize,
            "each executing run is a single run while the read-set is stale"
        );
    }
    assert_eq!(run.traced(), 0);
    assert!(run.slot().marker().is_some());
    assert!(run.slot().candidate(&run.env).is_none());
}

#[cfg(unix)]
#[test]
fn the_next_executing_run_is_traced_once_and_the_next_miss_proves_what_it_measured() {
    let run = ProofRun::new("stale-trace");
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);

    // The next executing run: one run, under the tracer (the bpf variant), no proving attempt.
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 1);
    assert_eq!(run.traced(), 1);
    // The probe and the traced run both ask for the bpf variant (the probe ends in `true`).
    let calls = run.tracer_calls();
    assert!(
        calls
            .iter()
            .filter(|call| !call.ends_with("true"))
            .all(|call| call.contains("--seccomp-bpf") && call.contains("check")),
        "{calls:?}"
    );
    assert_eq!(
        calls.iter().filter(|call| !call.ends_with("true")).count(),
        1
    );
    let candidate = run.slot().candidate(&run.env).expect("the measured set");
    assert!(candidate.cache_inputs.contains(&"docs/**".to_owned()));
    assert!(candidate.cache_inputs.contains(&"src/**".to_owned()));
    assert!(candidate.cache_inputs.contains(&".ci/**".to_owned()));
    assert_eq!(
        candidate.commit,
        git_text(run.root(), &["rev-parse", "HEAD"])
    );
    assert!(candidate.proof.is_none());
    // It keys nothing yet: the marker is still set, the lookups still use the manifest's set, and
    // the traced run's pass is stored under the whole-tree key (it did not prove the read-set).
    assert!(run.slot().marker().is_some());
    assert!(run.slot().proven(&run.env).is_none());
    let traced_tree = run.narrowed();
    assert!(read_record(&run.directory(), &traced_tree.key)
        .unwrap()
        .is_none());
    assert!(
        read_record(&run.directory(), &traced_tree.whole_tree().unwrap().key)
            .unwrap()
            .is_some(),
        "the traced run's pass is a whole-tree verdict"
    );

    // The next miss proves the candidate: one run, in the proving copy, which holds docs now.
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 2, "the proof is the run");
    assert_eq!(run.traced(), 1, "no second trace");
    // The proof event is the clearing rule: the marker and the candidate are gone, the set is the
    // check's proven measurement, and the verdict is stored under its key with the proof.
    assert!(run.slot().marker().is_none());
    assert!(run.slot().candidate(&run.env).is_none());
    let proven = run.slot().proven(&run.env).expect("the proven set");
    assert_eq!(proven.cache_inputs, candidate.cache_inputs);
    let proof = proven.proof.as_ref().expect("its proof");
    assert_eq!(proof.method, crate::narrowing::PROOF);
    assert_eq!(proof.commit.len(), 40);
    let narrowed = run.narrowed();
    assert_eq!(narrowed.scope(), "read-set");
    assert_eq!(
        narrowed.read_set_inputs(),
        Some(proven.measured.inputs.as_str())
    );
    let record = read_record(&run.directory(), &narrowed.key)
        .unwrap()
        .expect("the narrowed pass");
    assert!(record.proof.is_some());

    // From here on lookups take the proven set: a commit outside it is answered from the store,
    // one inside it (docs are in the set now) reruns.
    fs::write(run.root().join("README.md"), "# readme, revised\n").unwrap();
    commit_all(run.root(), "readme");
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(
        run.runs(),
        runs + 2,
        "a commit outside the read-set reuses the verdict"
    );
    fs::write(run.root().join("docs/guide.md"), "# guide, revised\n").unwrap();
    commit_all(run.root(), "guide");
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(
        run.runs(),
        runs + 3,
        "docs are in the measured read-set now"
    );
    assert_eq!(run.traced(), 1);
}

#[cfg(unix)]
#[test]
fn a_measurement_that_fails_its_proof_is_refused_and_nothing_measures_again() {
    let run = ProofRun::new("stale-refused");
    let runs = go_stale(&run);
    // The tracer misses the file the check really reads (a read it cannot see).
    run.tracer("ok", &["src/lib.rs", "Cargo.toml"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
    let candidate = run.slot().candidate(&run.env).expect("the measured set");
    assert!(!candidate.cache_inputs.contains(&"docs/**".to_owned()));

    // The proof of that set fails in the copy, the whole tree passes: it is refused.
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(
        run.runs(),
        runs + 3,
        "the failed proof and the whole-tree run"
    );
    let marker = run.slot().marker().expect("the marker");
    assert_eq!(marker.state, read_sets::MarkerState::Refused);
    assert!(run.slot().candidate(&run.env).is_none());
    assert!(run.slot().proven(&run.env).is_none());

    // And that is the end of it: single runs, no trace, no proving attempt.
    for revision in 3..=5 {
        touch_source(run.root(), revision);
        proof_run(run.root(), &run.env).unwrap();
        assert_eq!(run.runs(), runs + 1 + revision as usize);
    }
    assert_eq!(run.traced(), 1);
}

#[cfg(unix)]
#[test]
fn a_refused_check_starts_over_when_its_definition_changes() {
    let run = ProofRun::new("refused-definition");
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    let refused = run.slot();
    assert_eq!(
        refused.marker().expect("the marker").state,
        read_sets::MarkerState::Refused
    );
    assert_eq!(run.runs(), runs + 3);

    // The refusal holds as long as the definition does: one plain run per commit, no proof, no
    // trace.
    touch_source(run.root(), 3);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 4);
    assert_eq!(run.traced(), 1);

    // Something the key says besides the tree changes (a declared environment value here; a lock
    // or the toolchain do the same) while the check's commands stay as they are: another
    // definition, another slot. The refusal does not follow it.
    let mut changed = run.env.clone();
    changed.insert("RUSTFLAGS".into(), "-C target-cpu=native".into());
    let fresh = prepared_for(run.root(), &changed, &run.checks["verify"])
        .slot()
        .expect("a narrowed key has a slot");
    assert_ne!(fresh.id, refused.id);
    assert!(fresh.marker().is_none(), "the new definition starts clean");

    // It starts over from the manifest's measured set: proven again on its next miss (it fails,
    // the check reads docs now, and the whole-tree run passes), so the read-set is stale again
    // and not refused.
    touch_source(run.root(), 4);
    proof_run(run.root(), &changed).unwrap();
    assert_eq!(
        run.runs(),
        runs + 6,
        "the proving attempt and the whole-tree run"
    );
    assert_eq!(
        fresh.marker().expect("a marker of its own").state,
        read_sets::MarkerState::Stale
    );
    // The old definition's refusal is not touched.
    assert_eq!(
        refused.marker().expect("the old marker").state,
        read_sets::MarkerState::Refused
    );

    // And the new definition measures itself: the next executing run is the one traced run.
    touch_source(run.root(), 5);
    proof_run(run.root(), &changed).unwrap();
    assert_eq!(run.traced(), 2);
    assert!(fresh.candidate(&changed).is_some());
}

#[cfg(unix)]
#[test]
fn a_check_that_fails_under_the_tracer_leaves_nothing_and_the_next_pass_measures() {
    let run = ProofRun::new("stale-traced-red");
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    fs::write(run.root().join(".ci/check.sh"), script("false")).unwrap();
    commit_all(run.root(), "a red check");
    assert!(proof_run(run.root(), &run.env).is_err());
    assert_eq!(run.traced(), 1);
    assert_eq!(run.runs(), runs + 2, "a run without the tracer decides");
    assert!(run.slot().candidate(&run.env).is_none());
    let marker = run.slot().marker().expect("still stale");
    assert_eq!(
        (marker.state, marker.attempts),
        (read_sets::MarkerState::Stale, 0)
    );

    // Green again, on a tree that no earlier run has left a pass for: the next executing run measures.
    start_reading_docs(run.root());
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 2);
    assert!(run.slot().candidate(&run.env).is_some());
}

/// A check that only the tracer makes fail is a green check that cannot be measured.
#[cfg(unix)]
#[test]
fn a_check_that_fails_only_under_the_tracer_passes_and_is_not_traced_again() {
    let run = ProofRun::new("stale-traced-only-red");
    let runs = go_stale(&run);
    run.tracer("red", &[]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!((run.traced(), run.runs()), (1, runs + 1));
    let marker = run.slot().marker().expect("the marker");
    assert_eq!(marker.state, read_sets::MarkerState::Refused);
    let whole = run.narrowed().whole_tree().unwrap();
    assert!(read_record(&run.directory(), &whole.key).unwrap().is_some());

    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!((run.traced(), run.runs()), (1, runs + 2));
}

/// A traced run that is killed says nothing. It has counted, and after the second there is no third.
#[cfg(unix)]
#[test]
fn a_trace_that_never_ends_is_tried_twice_and_two_runs_never_trace_one_check_together() {
    let run = ProofRun::new("stale-traced-killed");
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    let slot = run.slot();
    let marker = slot.marker().expect("the marker");
    let first = slot.begin_trace(&marker, &lane()).unwrap().unwrap();
    // While it traces, another run does the check's work without a trace, and counts nothing.
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!((run.traced(), run.runs()), (0, runs + 1));
    assert_eq!(slot.marker().unwrap().attempts, 1);
    // It dies, and so does the next one.
    drop(first);
    drop(slot.begin_trace(&marker, &lane()).unwrap().unwrap());
    assert_eq!(slot.marker().unwrap().attempts, 2);
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!((run.traced(), run.runs()), (0, runs + 2));
    assert_eq!(
        slot.marker().unwrap().state,
        read_sets::MarkerState::Refused
    );
}

#[cfg(unix)]
#[test]
fn a_tracer_that_cannot_run_here_leaves_the_check_to_run_as_usual() {
    let run = ProofRun::new("stale-no-tracer");
    let runs = go_stale(&run);
    run.tracer("broken", &[]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 1);
    assert_eq!(run.traced(), 0);
    assert!(run.slot().candidate(&run.env).is_none());
    assert!(run.slot().marker().is_some());
    // The probe was the only call.
    assert!(run.tracer_calls().iter().all(|call| call.ends_with("true")));

    // Once the tracer works, the very next executing run measures.
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
    assert!(run.slot().candidate(&run.env).is_some());
}

#[cfg(unix)]
#[test]
fn a_check_that_lists_the_repository_root_is_measured_proven_and_bound_to_names_and_kinds() {
    let run = ProofRun::new("stale-root-listing");
    let runs = go_stale(&run);
    let slot = run.slot();
    run.tracer(
        "ok",
        &["src/lib.rs", "Cargo.toml", "docs/guide.md", "LISTROOT"],
    );
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
    // The listing narrows: the candidate keeps what was read and says the root was listed.
    let candidate = slot.candidate(&run.env).expect("the measured set");
    assert!(candidate.measured.root_listed);
    assert!(candidate.cache_inputs.contains(&"src/**".to_owned()));
    assert!(candidate.cache_inputs.contains(&"docs/**".to_owned()));
    assert!(!candidate
        .cache_inputs
        .iter()
        .any(|glob| glob.starts_with("README")));

    // The next miss proves it like any other set, and the key binds the names with their kinds.
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 2);
    assert!(slot.marker().is_none());
    let proven = slot.proven(&run.env).expect("the proven set");
    assert!(proven.measured.root_listed && proven.proof.is_some());
    let narrowed = run.narrowed();
    assert_eq!(narrowed.scope(), "read-set");
    assert!(narrowed.components.read_set.as_ref().unwrap().root_listed);

    // A content change outside the read-set keeps the key; a top-level file that becomes a
    // directory of the same name (same names, another kind) keys the whole tree.
    let before = narrowed.key.clone();
    fs::write(run.root().join("README.md"), "# readme, revised\n").unwrap();
    commit_all(run.root(), "readme");
    assert_eq!(
        run.narrowed().key,
        before,
        "a listed-only file's content is not an input"
    );
    fs::remove_file(run.root().join("README.md")).unwrap();
    fs::create_dir_all(run.root().join("README.md")).unwrap();
    fs::write(run.root().join("README.md/index.md"), "# readme\n").unwrap();
    commit_all(run.root(), "readme becomes a directory");
    assert_eq!(
        run.narrowed().scope(),
        "tree",
        "a kind the listing showed changed"
    );
}

#[cfg(unix)]
#[test]
fn a_candidate_that_does_not_narrow_this_tree_is_dropped_and_measured_again() {
    let run = ProofRun::new("stale-unusable-candidate");
    let runs = go_stale(&run);
    let slot = run.slot();
    let marker = slot.marker().expect("the marker");
    // A measurement made for another layout of the tree cannot be proven here.
    let bogus = slot
        .record(
            vec!["src/**".into(), "Cargo.toml".into(), ".ci/**".into()],
            ("0".repeat(64), false),
            &marker.base,
            &marker.since,
            3,
            &lane(),
        )
        .unwrap();
    slot.store_candidate(&bogus, &marker, &run.env).unwrap();
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    // No proving attempt on it: one traced run, which replaces it with a measurement of this tree.
    assert_eq!(run.runs(), runs + 1);
    assert_eq!(run.traced(), 1);
    let measured = slot.candidate(&run.env).expect("the new measurement");
    assert_ne!(measured.measured.layout, bogus.measured.layout);
}

#[cfg(unix)]
#[test]
fn the_marker_applies_to_exactly_the_read_set_it_declared_stale() {
    let run = ProofRun::new("stale-exact");
    go_stale(&run);
    let slot = run.slot();
    let stale = run.narrowed();
    let inputs = stale.read_set_inputs().unwrap().to_owned();
    assert!(matches!(
        slot.state(&inputs, &run.env),
        read_sets::State::Stale { .. }
    ));
    // A person measured again and put new lines on the check: another digest, another read-set.
    assert_eq!(
        slot.state(&"0".repeat(64), &run.env),
        read_sets::State::Open
    );
}

#[cfg(unix)]
#[test]
fn a_stored_set_applies_only_while_the_manifest_is_the_measurement_it_replaced() {
    let run = ProofRun::new("stale-lineage");
    go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    let proven = run.slot().proven(&run.env).expect("the proven set");
    let with_store = run.narrowed();
    assert_eq!(
        with_store.read_set_inputs(),
        Some(proven.measured.inputs.as_str())
    );
    assert_eq!(with_store.lineage(), Some(proven.base.as_str()));

    // A person measures again: the check carries other lines. The store's lineage descends from
    // the old measurement, so the manifest's own set is used.
    let mut remeasured = run.checks["verify"].clone();
    remeasured.cache_inputs = Some(vec![
        "src/**".into(),
        "Cargo.toml".into(),
        "docs/**".into(),
        "README.md".into(),
        ".ci/**".into(),
    ]);
    let globs = remeasured.cache_inputs.clone().unwrap();
    let mut provenance = measured_provenance(run.root(), &remeasured, &globs, false).unwrap();
    provenance.tool = "b".repeat(40);
    remeasured.cache_inputs_measured = Some(provenance.clone());
    let manifest = prepared_for(run.root(), &run.env, &remeasured);
    assert_eq!(manifest.scope(), "read-set");
    assert_eq!(manifest.read_set_inputs(), Some(provenance.inputs.as_str()));
    assert_ne!(manifest.read_set_inputs(), with_store.read_set_inputs());
    // Not only because the new list has a slot of its own: a set is asked for its lineage.
    let applies = |check: &crate::Check| {
        read_sets::overlay(
            Some(&run.directory()),
            &repository_identity(run.root(), &run.env),
            "verify",
            check,
            &with_store.definition,
            &run.env,
        )
        .is_some()
    };
    assert!(applies(&run.checks["verify"]));
    assert!(!applies(&remeasured));
}

#[cfg(unix)]
#[test]
fn a_stored_file_that_cannot_be_trusted_is_ignored() {
    use std::os::unix::fs::symlink;
    let run = ProofRun::new("stale-hygiene");
    go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    let slot = run.slot();
    assert!(slot.proven(&run.env).is_some());
    let measured = run.directory().join(read_sets::DIR);
    let file = measured.join(format!("{}.proven.json", slot.id));

    // Another binary than the release channel names: not trusted.
    let mut other = run.env.clone();
    let channel_file = run.scratch.path().join("other-channel.json");
    channel(&channel_file, &"d".repeat(64));
    other.insert(
        "CCID_CHANNEL_FILE".into(),
        channel_file.as_os_str().to_owned(),
    );
    assert!(slot.proven(&other).is_none());

    // Garbage, an oversized file, a symlink: never parsed as a set.
    let original = fs::read(&file).unwrap();
    fs::write(&file, b"{").unwrap();
    assert!(slot.proven(&run.env).is_none());
    fs::write(&file, vec![b' '; (MAX_RECORD_BYTES + 1) as usize]).unwrap();
    assert!(slot.proven(&run.env).is_none());
    fs::remove_file(&file).unwrap();
    let elsewhere = run.scratch.path().join("elsewhere.json");
    fs::write(&elsewhere, &original).unwrap();
    symlink(&elsewhere, &file).unwrap();
    assert!(slot.proven(&run.env).is_none());
    fs::remove_file(&file).unwrap();
    fs::write(&file, &original).unwrap();
    assert!(slot.proven(&run.env).is_some());

    // A set whose list was edited after the measurement is not the measured list.
    let mut edited: serde_json::Value = serde_json::from_slice(&original).unwrap();
    edited["cache_inputs"] = serde_json::json!(["**"]);
    fs::write(&file, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(slot.proven(&run.env).is_none());
    // A set that names another check definition is not this slot's.
    let mut other_check: serde_json::Value = serde_json::from_slice(&original).unwrap();
    other_check["check"] = serde_json::json!("lint");
    fs::write(&file, serde_json::to_vec(&other_check).unwrap()).unwrap();
    assert!(slot.proven(&run.env).is_none());
}

#[cfg(unix)]
#[test]
fn an_edited_check_starts_a_slot_of_its_own() {
    let run = ProofRun::new("stale-edited");
    go_stale(&run);
    let slot = run.slot();
    let mut edited = run.checks["verify"].clone();
    edited.commands = vec![vec!["sh".into(), ".ci/other.sh".into()]];
    let other = prepared_for(run.root(), &run.env, &edited);
    // The measurement no longer matches the edited definition: the whole tree, and no slot.
    assert_eq!(other.scope(), "tree");
    assert!(other.slot().is_none());
    assert!(slot.marker().is_some());
}

#[cfg(unix)]
#[test]
fn a_new_staleness_drops_the_candidate_measured_for_the_old_one() {
    let run = ProofRun::new("stale-new-event");
    go_stale(&run);
    let slot = run.slot();
    let marker = slot.marker().expect("the marker");
    let candidate = slot
        .record(
            vec!["src/**".into(), "Cargo.toml".into(), ".ci/**".into()],
            (run.narrowed().layout(false), false),
            &marker.base,
            &marker.since,
            3,
            &lane(),
        )
        .unwrap();
    slot.store_candidate(&candidate, &marker, &run.env).unwrap();
    assert!(slot.candidate(&run.env).is_some());

    // Another read-set is found stale (a person measured again in between): what was measured
    // for the first staleness describes nothing the new marker is about.
    let other = "1".repeat(64);
    slot.mark_stale(&other, &marker.base, &marker.since, &lane(), &run.env)
        .unwrap();
    assert!(slot.candidate(&run.env).is_none());
    assert!(matches!(
        slot.state(&other, &run.env),
        read_sets::State::Stale {
            candidate: None,
            ..
        }
    ));
}

/// A run with a skipped test leaves no verdict, and read less than the check does: neither its trace
/// nor its proof says anything about the check's read-set.
#[cfg(unix)]
#[test]
fn a_run_with_a_skipped_test_measures_and_proves_nothing() {
    let run = ProofRun::new("stale-skipped");
    go_stale(&run);
    let skipped = run.scratch.path().join("bin/skipped");
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);

    fs::write(&skipped, "\"t_guide: no guide\"").unwrap();
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
    assert!(run.slot().candidate(&run.env).is_none());
    assert!(run.slot().marker().is_some());

    // Every test ran: now the trace is a measurement.
    fs::remove_file(&skipped).unwrap();
    touch_source(run.root(), 2);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 2);
    let candidate = run.slot().candidate(&run.env).expect("the measured set");

    // It passes in the copy, but a test was skipped there: the set stays unproven.
    fs::write(&skipped, "\"t_guide: no guide\"").unwrap();
    touch_source(run.root(), 3);
    proof_run(run.root(), &run.env).unwrap();
    assert!(run.slot().proven(&run.env).is_none());
    assert_eq!(run.slot().candidate(&run.env), Some(candidate));
    assert!(run.slot().marker().is_some());

    fs::remove_file(&skipped).unwrap();
    touch_source(run.root(), 4);
    proof_run(run.root(), &run.env).unwrap();
    assert!(run.slot().proven(&run.env).is_some());
    let key = run.narrowed().key;
    assert!(read_record(&run.directory(), &key).unwrap().is_some());
}

/// Two runs at once: the one that started earlier ends later. What it found is about a state the
/// other run has left behind, so it changes nothing.
#[cfg(unix)]
#[test]
fn a_run_that_ends_late_undoes_nothing_another_run_stored() {
    let run = ProofRun::new("stale-late");
    go_stale(&run);
    let slot = run.slot();
    let marker = slot.marker().expect("the marker");
    let measured = |commit: &str| {
        slot.record(
            vec!["src/**".into(), "docs/**".into(), ".ci/**".into()],
            (run.narrowed().layout(false), false),
            &marker.base,
            commit,
            3,
            &lane(),
        )
        .unwrap()
    };
    let older = measured(&"1".repeat(40));
    let newer = measured(&"2".repeat(40));
    let mark = |since: &str| {
        slot.mark_stale(&marker.stale_inputs, &marker.base, since, &lane(), &run.env)
            .unwrap();
    };
    slot.store_candidate(&newer, &marker, &run.env).unwrap();

    // The late run failed the same proof: the marker and the measurement made for it stay.
    mark(&"3".repeat(40));
    assert_eq!(slot.candidate(&run.env).as_ref(), Some(&newer));
    assert_eq!(slot.marker().unwrap().since, marker.since);
    // It traced as well, or it tried an older measurement: the newer one stays, and is not refused.
    slot.store_candidate(&older, &marker, &run.env).unwrap();
    slot.store_whole_tree(&older, &marker, &run.env).unwrap();
    slot.refuse(&marker, Some(&older), &lane()).unwrap();
    slot.drop_candidate(&older).unwrap();
    let proof = |commit: &str| read_sets::SetProof {
        method: crate::narrowing::PROOF.to_owned(),
        files: 1,
        of: 2,
        commit: commit.to_owned(),
    };
    slot.promote(&older, proof(&"3".repeat(40))).unwrap();
    assert_eq!(slot.candidate(&run.env).as_ref(), Some(&newer));
    assert_eq!(slot.marker().unwrap().state, read_sets::MarkerState::Stale);
    assert!(slot.proven(&run.env).is_none());

    // The newer one is proven. A run that still judged the manifest's set does not mark it again.
    slot.promote(&newer, proof(&"4".repeat(40))).unwrap();
    assert!(slot.proven(&run.env).is_some() && slot.marker().is_none());
    mark(&"5".repeat(40));
    assert!(slot.marker().is_none(), "the replaced set is not marked");
    // The proven set itself can go stale like any other.
    slot.mark_stale(
        &newer.measured.inputs,
        &marker.base,
        &"6".repeat(40),
        &lane(),
        &run.env,
    )
    .unwrap();
    assert!(slot.marker().is_some());
}

#[cfg(unix)]
#[test]
fn the_traced_run_has_no_compile_cache_and_writes_the_receipt_the_executor_would() {
    let mut run = ProofRun::new("stale-traced-env");
    run.env
        .insert("RUSTC_WRAPPER".into(), "sccache-corbet".into());
    run.env
        .insert("CCID_COMPILE_CACHE_CONFIG".into(), "/nonexistent".into());
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.traced(), 1);
    assert_eq!(run.runs(), runs + 1);
    let seen = fs::read_to_string(run.scratch.path().join("bin/strace-env")).unwrap();
    // A cache hit would hide the compiler's reads: none of the cache variables reaches the check.
    assert!(!seen.contains("RUSTC_WRAPPER="), "{seen}");
    assert!(!seen.contains("CCID_COMPILE_CACHE_CONFIG="), "{seen}");
    assert!(!seen.contains("CCID_RESULT_CACHE="), "{seen}");
    // The receipt the cached executor declares as the task's output is the traced run's too.
    assert!(
        seen.contains(&format!(
            "CCID_RECEIPT={}",
            run.root().join(".ccid/results/verify.jsonl").display()
        )),
        "{seen}"
    );
    assert!(run.root().join(".ccid/results/verify.jsonl").exists());
}

#[cfg(unix)]
#[test]
fn a_run_inside_a_ccid_check_is_never_traced() {
    let mut run = ProofRun::new("stale-inside-check");
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    // The nested ccid would wait for the target lock its parent holds.
    run.env
        .insert("CCID_TARGET_LOCK_HELD".into(), "/nonexistent".into());
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 1);
    assert_eq!(run.traced(), 0);
    assert!(run.tracer_calls().is_empty());
}

#[cfg(unix)]
#[test]
fn a_local_build_never_measures() {
    let run = ProofRun::new("stale-local-build");
    let runs = go_stale(&run);
    run.tracer("ok", &["src/lib.rs", "Cargo.toml", "docs/guide.md"]);
    // `unversioned`: no key narrows on a measurement that names it.
    crate::narrowing::test_revision::set(Some("unversioned"));
    touch_source(run.root(), 1);
    proof_run(run.root(), &run.env).unwrap();
    assert_eq!(run.runs(), runs + 1);
    assert_eq!(run.traced(), 0);
    assert!(run.slot().candidate(&run.env).is_none());
}

/// A committed symlink (even a dangling one) is keyed by its target: the tree stays keyable, and a changed target changes the key.
#[test]
#[cfg(unix)]
fn a_committed_symlink_is_keyed_by_its_target() {
    let fixture = fixture("committed-symlink");
    let root = fixture.path();
    std::os::unix::fs::symlink("../missing", root.join("link")).unwrap();
    commit_all(root, "add a dangling symlink");
    let first = tree_digest(root, "HEAD").expect("a tree with a symlink must stay keyable");
    fs::remove_file(root.join("link")).unwrap();
    std::os::unix::fs::symlink("../elsewhere", root.join("link")).unwrap();
    commit_all(root, "retarget");
    assert_ne!(first, tree_digest(root, "HEAD").unwrap());
}

#[cfg(unix)]
/// A directory holding fake `cargo`/`rustc` programs that answer `-vV` / `--version` with `text`.
fn fake_toolchain(directory: &Path, text: &str) {
    fs::create_dir_all(directory).unwrap();
    for name in ["cargo", "rustc"] {
        let path = directory.join(name);
        ccidl::testkit::write_program(&path, format!("#!/bin/sh\necho '{name} {text}'\n"));
    }
}

#[cfg(unix)]
fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[cfg(unix)]
#[test]
fn two_cargos_in_one_check_are_keyed_apart_and_a_single_cargo_keeps_its_key() {
    let scratch = tempfile::tempdir().unwrap();
    let stable = scratch.path().join("stable");
    let nightly = scratch.path().join("nightly");
    fake_toolchain(&stable, "1.100.0 stable");
    fake_toolchain(&nightly, "1.102.0 nightly");
    let environment = |path: String| {
        let mut env = Environment::new();
        env.insert("PATH".into(), path.into());
        env
    };
    let stable_env = environment(format!("{}:/usr/bin:/bin", stable.display()));

    // A single toolchain: the plain role keys, exactly as before.
    let single = crate::Check {
        kind: "commands".into(),
        commands: vec![argv(&["cargo", "test"])],
        cache_tools: vec![argv(&["cargo", "--version"])],
        ..Default::default()
    };
    let one = toolchain(&single, &stable_env).unwrap();
    assert!(one.contains_key("cargo"), "{one:?}");
    assert!(!one.keys().any(|key| key.starts_with("cargo.")), "{one:?}");
    let digest = |tools: &BTreeMap<String, String>, role: &str| tools[role].clone();
    let again = toolchain(&single, &stable_env).unwrap();
    assert_eq!(one, again);

    // The same check also runs a pinned nightly cargo by absolute path: two tools, one name.
    let nightly_cargo = nightly.join("cargo").display().to_string();
    let mut both = single.clone();
    both.commands.push(argv(&[&nightly_cargo, "llvm-cov"]));
    let split = toolchain(&both, &stable_env).expect("two cargos are keyed, not refused");
    assert!(!split.contains_key("cargo"), "{split:?}");
    let cargos: Vec<&String> = split
        .keys()
        .filter(|key| key.starts_with("cargo."))
        .collect();
    assert_eq!(cargos.len(), 2, "{split:?}");
    // The stable cargo keeps the digest it has alone; the key only gains the nightly one.
    assert!(split.values().any(|d| *d == digest(&one, "cargo")));
    // Order of the commands does not change the key.
    let mut reversed = both.clone();
    reversed.commands.reverse();
    assert_eq!(split, toolchain(&reversed, &stable_env).unwrap());
    // Different nightly bytes give a different key; the same bytes the same key.
    fake_toolchain(&nightly, "1.103.0 nightly");
    assert_ne!(split, toolchain(&both, &stable_env).unwrap());
}

#[test]
fn bind_tool_is_order_independent_for_three_tools() {
    let digests: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|seed| format!("{:x}", Sha256::digest(seed.as_bytes())))
        .collect();
    let mut first = BTreeMap::new();
    let mut second = BTreeMap::new();
    for digest in &digests {
        bind_tool(&mut first, "cargo", digest.clone());
    }
    for digest in digests.iter().rev() {
        bind_tool(&mut second, "cargo", digest.clone());
        bind_tool(&mut second, "cargo", digest.clone());
    }
    assert_eq!(first, second);
    assert_eq!(first.len(), 3);
}

/// The runners' shape (read on a runner): `CC="sccache-corbet cc"`, `CXX="sccache-corbet c++"`, `RUSTC_WRAPPER=kache-corbet`,
/// every program on `PATH` by its bare name. A cargo check keys the compilers, not the whole `CC` value as one program name.
#[cfg(unix)]
#[test]
fn a_cargo_check_on_the_runners_keys_the_compiler_behind_a_launcher() {
    let tools = tempfile::tempdir().unwrap();
    fake_toolchain(tools.path(), "1.100.0 stable");
    for (name, answer) in [
        ("cc", "cc (GCC) 15.3.0"),
        ("c++", "c++ (GCC) 15.3.0"),
        ("sccache-corbet", "launcher one"),
        ("kache-corbet", "wrapper one"),
    ] {
        ccidl::testkit::write_program(
            &tools.path().join(name),
            format!("#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo x86_64-linux-gnu; else echo '{answer}'; fi\n"),
        );
    }
    let mut env = environment();
    env.insert("PATH".into(), tools.path().as_os_str().to_owned());
    env.insert("CC".into(), "sccache-corbet cc".into());
    env.insert("CXX".into(), "sccache-corbet c++".into());
    env.insert("RUSTC_WRAPPER".into(), "kache-corbet".into());
    let cargo = crate::Check {
        kind: "cargo".into(),
        ..Default::default()
    };
    let tools_of = |env: &Environment| toolchain(&cargo, env);
    let keyed = tools_of(&env).expect("the verdict key resolves the runner's CC and CXX");
    assert!(
        keyed.contains_key("cc") && keyed.contains_key("cxx"),
        "{keyed:?}"
    );
    // The compilers are keyed by what they answer: another gcc release is another key.
    ccidl::testkit::write_program(
        &tools.path().join("cc"),
        "#!/bin/sh\necho 'cc (GCC) 15.4.0'\n",
    );
    assert_ne!(tools_of(&env).unwrap()["cc"], keyed["cc"]);
    ccidl::testkit::write_program(
        &tools.path().join("cc"),
        "#!/bin/sh\nif [ \"$1\" = -dumpmachine ]; then echo x86_64-linux-gnu; else echo 'cc (GCC) 15.3.0'; fi\n",
    );
    // The launcher and the wrapper are cache plumbing, outside the verdict key: another release of either keys the same.
    ccidl::testkit::write_program(
        &tools.path().join("sccache-corbet"),
        "#!/bin/sh\necho 'launcher two'\n",
    );
    ccidl::testkit::write_program(
        &tools.path().join("kache-corbet"),
        "#!/bin/sh\necho 'wrapper two'\n",
    );
    assert_eq!(tools_of(&env).unwrap(), keyed);
    // A missing compiler is still no verdict, named by its program.
    env.insert("CC".into(), "sccache-corbet missing-cc".into());
    let error = tools_of(&env).unwrap_err().to_string();
    assert_eq!(error, "Verdict key cannot resolve tool \"missing-cc\"");
}

/// `trusted` admits an earlier release's records only to the `default` release it was derived for.
#[test]
fn a_trusted_earlier_release_is_admitted_only_by_the_default_release() {
    let entry = |c: char, r: char| ChannelEntry {
        revision: r.to_string().repeat(40),
        sha256: c.to_string().repeat(64),
    };
    let tool = |c: char, r: char| Tool {
        sha256: c.to_string().repeat(64),
        source_revision: r.to_string().repeat(40),
    };
    let channel = Channel {
        default: entry('a', '1'),
        classes: [("canary".to_owned(), entry('b', '2'))].into(),
        trusted: vec![entry('c', '3')],
        trusted_for: Some("1".repeat(40)),
    };
    // The current releases admit each other, whoever reads.
    assert!(channel_admits(&channel, &tool('a', '1'), || None));
    assert!(channel_admits(&channel, &tool('b', '2'), || None));
    // The trusted earlier release: for the default binary only.
    assert!(channel_admits(&channel, &tool('c', '3'), || Some(tool(
        'a', '1'
    ))));
    assert!(!channel_admits(&channel, &tool('c', '3'), || Some(tool(
        'b', '2'
    ))));
    assert!(!channel_admits(&channel, &tool('c', '3'), || None));
    // The same digest under another revision is another binary; a release not listed is refused.
    assert!(!channel_admits(&channel, &tool('c', '4'), || Some(tool(
        'a', '1'
    ))));
    assert!(!channel_admits(&channel, &tool('d', '3'), || Some(tool(
        'a', '1'
    ))));
    // A list derived for another default (a bump that kept the old list), or one that names none, admits nothing.
    for trusted_for in [Some("9".repeat(40)), None] {
        let stale = Channel {
            default: entry('a', '1'),
            classes: BTreeMap::new(),
            trusted: vec![entry('c', '3')],
            trusted_for,
        };
        assert!(!channel_admits(&stale, &tool('c', '3'), || Some(tool(
            'a', '1'
        ))));
        assert!(channel_admits(&stale, &tool('a', '1'), || None));
    }
    // Without the list (an older channel file) nothing earlier is admitted.
    let bare: Channel = serde_json::from_str(&format!(
        r#"{{"default":{{"revision":"{}","sha256":"{}"}}}}"#,
        "1".repeat(40),
        "a".repeat(64)
    ))
    .unwrap();
    assert!(bare.trusted.is_empty());
    assert!(!channel_admits(&bare, &tool('c', '3'), || Some(tool(
        'a', '1'
    ))));
}

fn record_as(prepared: &Prepared, kind: ProducerKind, env: &Environment) {
    record_success(
        std::slice::from_ref(prepared),
        &BTreeSet::new(),
        &BTreeMap::new(),
        &Producer {
            kind,
            identity: None,
        },
        30,
        env,
    )
    .unwrap();
}

/// The environment of a lane and of a runner on one store, with this binary named by the channel.
fn lane_and_runner(store: &Path) -> (Environment, Environment) {
    let mut lane = store_environment(store);
    let channel = store.join("channel.json");
    channel_of_this_binary(&channel);
    lane.insert("CCID_CHANNEL_FILE".into(), channel.into_os_string());
    let mut runner = lane.clone();
    runner.insert("CI".into(), "true".into());
    runner.insert("ACT".into(), "true".into());
    (lane, runner)
}

#[test]
fn a_runner_never_takes_a_pass_made_elsewhere_unless_the_check_declares_it() {
    let fixture = fixture("runner");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let (lane, runner) = lane_and_runner(store.path());

    let made = prepared_for(root, &lane, &check());
    record_as(&made, ProducerKind::Lane, &lane);
    assert_eq!(lookup(&made, &lane).status, Status::Hit);
    // The runner markers are in the key, declared or not.
    let asked = prepared_for(root, &runner, &check());
    assert_ne!(asked.key, made.key);
    assert_eq!(lookup(&asked, &runner).status, Status::Miss);
    // A lane that sets the markers itself computes the runner's key: its pass still does not count there.
    let mut faked = runner.clone();
    faked.insert(
        "CCID_RESULT_CACHE".into(),
        store.path().join("other").into_os_string(),
    );
    fs::create_dir_all(store.path().join("other")).unwrap();
    let in_faked = prepared_for(root, &faked, &check());
    record_as(&in_faked, ProducerKind::Lane, &faked);
    assert_eq!(lookup(&in_faked, &faked).status, Status::Miss);
    record_as(&in_faked, ProducerKind::Ci, &faked);
    // Any one marker is enough to tell the two apart.
    for marker in [
        "CI",
        "ACT",
        "GITHUB_ACTIONS",
        "FORGEJO_ACTIONS",
        "GITEA_ACTIONS",
    ] {
        let mut one = lane.clone();
        one.insert(marker.into(), "true".into());
        assert_ne!(prepared_for(root, &one, &check()).key, made.key, "{marker}");
    }

    let portable = crate::Check {
        cache_portable: true,
        ..check()
    };
    let made = prepared_for(root, &lane, &portable);
    record_as(&made, ProducerKind::Lane, &lane);
    let asked = prepared_for(root, &runner, &portable);
    assert_ne!(asked.key, made.key);
    assert_eq!(lookup(&asked, &runner).status, Status::Hit);
}

#[test]
fn a_run_in_which_a_test_was_skipped_leaves_no_pass() {
    let fixture = fixture("skipped");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let (lane, runner) = lane_and_runner(store.path());
    let asked = prepared_for(root, &lane, &check());
    let directory = store.path().join(STORE_DIR);

    receipt(root, "verify", &["SKIPPED: no sandbox here"]);
    for (kind, env) in [(ProducerKind::Lane, &lane), (ProducerKind::Ci, &runner)] {
        record_as(&asked, kind, env);
        assert!(read_record(&directory, &asked.key).unwrap().is_none());
    }
    // A receipt that does not say, or none at all, is no evidence that every test ran.
    fs::write(
        root.join(".ccid/results/verify.jsonl"),
        "{\"event\":\"check-success\",\"check\":\"verify\"}\n",
    )
    .unwrap();
    record_as(&asked, ProducerKind::Lane, &lane);
    fs::remove_file(root.join(".ccid/results/verify.jsonl")).unwrap();
    record_as(&asked, ProducerKind::Lane, &lane);
    assert!(read_record(&directory, &asked.key).unwrap().is_none());

    receipt(root, "verify", &[]);
    record_as(&asked, ProducerKind::Lane, &lane);
    assert_eq!(lookup(&asked, &lane).status, Status::Hit);
}

#[test]
fn the_reason_for_no_verdict_names_every_skipped_test() {
    let fixture = fixture("skip-names");
    let root = fixture.path();
    receipt(root, "verify", &["t_net: no network", "t_tool: no strace"]);
    let (reason, skipped) = crate::skips::refusal(root, "verify").unwrap();
    assert!(
        reason.contains("t_net: no network") && reason.contains("t_tool: no strace"),
        "{reason}"
    );
    assert_eq!(skipped, ["t_net: no network", "t_tool: no strace"]);
    receipt(root, "verify", &[]);
    assert!(crate::skips::refusal(root, "verify").is_none());
    assert!(crate::skips::refusal(root, "other").is_some());
}

#[test]
fn a_profile_setting_of_the_environment_is_in_the_key() {
    let fixture = fixture("profile-setting");
    let root = fixture.path();
    let store = tempfile::tempdir().unwrap();
    let (plain, _) = lane_and_runner(store.path());
    let mut unchecked = plain.clone();
    unchecked.insert("CARGO_PROFILE_DEV_OVERFLOW_CHECKS".into(), "false".into());
    let made = prepared_for(root, &unchecked, &check());
    receipt(root, "verify", &[]);
    record_as(&made, ProducerKind::Lane, &unchecked);
    assert_eq!(lookup(&made, &unchecked).status, Status::Hit);
    // The pass of the check without overflow checks is not the pass of the check.
    let asked = prepared_for(root, &plain, &check());
    assert_ne!(asked.key, made.key);
    assert_eq!(lookup(&asked, &plain).status, Status::Miss);
}

/// A run may be told another commit than the one that is checked out (`CI_COMMIT_SHA`). Its key names
/// that commit's files while the check sees all that are there, so a stored pass may neither answer
/// such a run nor come out of it. What counts is the tree: a commit with the same one is the same.
#[cfg(unix)]
#[test]
fn a_commit_with_another_tree_than_the_checkout_reads_and_stores_no_pass() {
    let run = ProofRun::new("other-tree");
    let root = run.root();
    let store = || {
        fs::read_dir(run.directory()).map_or(0, |entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "json"))
                .count()
        })
    };
    let told = |commit: &str| {
        let mut env = run.env.clone();
        env.insert("CI_COMMIT_SHA".into(), commit.into());
        proof_run(root, &env)
    };
    fs::write(root.join(".ci/check.sh"), script("test ! -e src/refused")).unwrap();
    commit_all(root, "refuses a file");
    proof_run(root, &run.env).unwrap();
    assert_eq!((run.runs(), store()), (1, 1));
    let good = commit(root, None, &run.env).unwrap();

    // The same tree under another commit id: a hit.
    git(
        root,
        &["commit", "--quiet", "--allow-empty", "-m", "restacked"],
    );
    let same = commit(root, None, &run.env).unwrap();
    git(root, &["checkout", "--quiet", "--detach", &good]);
    assert_ne!(same, good);
    told(&same).unwrap();
    assert_eq!((run.runs(), store()), (1, 1));

    // The checkout holds a file the commit named does not: that commit's pass does not answer for it.
    fs::write(root.join("src/refused"), "").unwrap();
    commit_all(root, "broken");
    let broken = commit(root, None, &run.env).unwrap();
    assert!(
        told(&good).is_err(),
        "the stored pass answered for another tree"
    );
    assert_eq!((run.runs(), store()), (2, 1));

    // The other way round: the good files pass, and nothing is stored for the broken commit.
    git(root, &["checkout", "--quiet", "--detach", &good]);
    told(&broken).unwrap();
    assert_eq!((run.runs(), store()), (3, 1));
    // A commit this checkout does not have.
    told(&"1".repeat(40)).unwrap();
    assert_eq!((run.runs(), store()), (4, 1));
}
