//! The central release channel (channel.json) must name real releases: a malformed entry would stop every repository that follows the channel.

use serde_json::Value;

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn channel_json_names_full_commit_ids_and_sha256_digests() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut entries = vec![&channel["default"]];
    if let Some(classes) = channel["classes"].as_object() {
        entries.extend(classes.values());
    }
    assert!(!entries.is_empty());
    for entry in entries {
        let revision = entry["revision"].as_str().unwrap_or_default();
        let digest = entry["sha256"].as_str().unwrap_or_default();
        assert!(
            is_hex(revision, 40),
            "channel revision {revision:?} is not a full commit id"
        );
        assert!(
            is_hex(digest, 64),
            "channel digest {digest:?} is not a sha256"
        );
    }
}

/// Where the runner serves releases (`CCID_TOOL_URL`, the package base): every channel entry must exist there with exactly the digest the channel names. Runs when the
/// runner provides the base (CI on the heavy runner); a workstation without it only checks the format above.
#[test]
fn channel_json_entries_are_published_with_the_named_digest() {
    use sha2::{Digest, Sha256};
    let Some(base) = std::env::var("CCID_TOOL_URL")
        .ok()
        .filter(|value| !value.is_empty())
    else {
        eprintln!("CCID_TOOL_URL is not set: published-digest check skipped");
        let _ = std::fs::write(marker(), "skipped: CCID_TOOL_URL is not set\n");
        return;
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut entries = vec![("default", &channel["default"])];
    if let Some(classes) = channel["classes"].as_object() {
        entries.extend(classes.iter().map(|(class, entry)| (class.as_str(), entry)));
    }
    let mut checked = std::collections::BTreeSet::new();
    for (class, entry) in entries {
        let revision = entry["revision"].as_str().unwrap();
        let digest = entry["sha256"].as_str().unwrap();
        // The shim downloads `ccid-<triple>` of the runner (CCID_TOOL_TRIPLE): the `macos` class names the macOS binary, every other class the Linux one.
        let file = if class == "macos" {
            "ccid-x86_64-apple-darwin"
        } else {
            "ccid-x86_64-unknown-linux-gnu"
        };
        if !checked.insert((revision.to_owned(), digest.to_owned(), file)) {
            continue;
        }
        let output = std::process::Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-time",
                "300",
            ])
            .arg(format!("{base}/{revision}/{file}"))
            .output()
            .expect("curl runs");
        assert!(
            output.status.success(),
            "release {revision} ({file}, class {class}) cannot be fetched from the package registry: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let actual = format!("{:x}", Sha256::digest(&output.stdout));
        assert_eq!(
            actual, digest,
            "release {revision} ({file}, class {class}): the registry's digest differs from the channel's"
        );
    }
    eprintln!(
        "channel.json: {} release(s) fetched and digest-checked",
        checked.len()
    );
}

/// Evidence for operators: a passing test prints nothing in the CI log, so the outcome (checked or skipped) is also written below the target directory.
fn marker() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("channel-check.txt")
}

/// The channel also carries the fleet data (`fleet`), which must be valid: every `fleet = true` check of every repository reads it.
#[test]
fn channel_json_carries_valid_fleet_data() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let bytes = std::fs::read(path).unwrap();
    let fleet = ccid::fleet::from_channel(&bytes).unwrap();
    assert_eq!(fleet.schema, ccid::fleet::SCHEMA);
    assert_eq!(fleet.digest().unwrap().len(), 64);
    // The release selection the shim reads sits beside it, unchanged in shape.
    let channel: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(channel["default"]["revision"].is_string());
    assert!(channel["classes"].is_object());
}

/// The tools of the pipeline (`cidr`, `cidd`) are members of the channel, `tools.<name>`, with the shape of the channel's own
/// release selection: a `default` and per-class overrides, each a full commit id and a sha256. The member of a tool is added
/// when its first release is published and its digest verified; any member that is there must be well formed, because the
/// release and delivery jobs of every repository that renders them run the binary it names.
#[test]
fn channel_json_tool_members_name_full_commit_ids_and_sha256_digests() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("channel.json");
    let channel: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let Some(tools) = channel.get("tools") else {
        return;
    };
    for (name, member) in tools.as_object().expect("tools is an object") {
        assert!(
            ["cidr", "cidd"].contains(&name.as_str()),
            "the channel names a tool no pipeline step fetches: {name}"
        );
        let mut entries = vec![&member["default"]];
        if let Some(classes) = member["classes"].as_object() {
            entries.extend(classes.values());
        }
        for entry in entries {
            let revision = entry["revision"].as_str().unwrap_or_default();
            let digest = entry["sha256"].as_str().unwrap_or_default();
            assert!(is_hex(revision, 40), "{name}: revision {revision:?}");
            assert!(is_hex(digest, 64), "{name}: digest {digest:?}");
        }
    }
}

/// `verdict_sources.toml`: the files that decide a verdict, and the stated exceptions.
struct VerdictSources {
    ccid: Vec<String>,
    cmnp: Vec<String>,
    unchanged: Vec<Unchanged>,
}

struct Unchanged {
    commit: String,
    file: String,
    why: String,
}

impl VerdictSources {
    fn read(text: &str) -> Self {
        let table: toml::Table = toml::from_str(text).expect("verdict_sources.toml is TOML");
        let strings = |key: &str| -> Vec<String> {
            table[key]
                .as_array()
                .unwrap_or_else(|| panic!("verdict_sources.toml: {key} is a list"))
                .iter()
                .map(|value| value.as_str().expect("a path").to_owned())
                .collect()
        };
        let field = |entry: &toml::Value, key: &str| -> String {
            entry
                .get(key)
                .and_then(toml::Value::as_str)
                .unwrap_or_else(|| panic!("verdict_sources.toml: unchanged needs {key}"))
                .to_owned()
        };
        let unchanged = table
            .get("unchanged")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .map(|entry| Unchanged {
                commit: field(entry, "commit"),
                file: field(entry, "file"),
                why: field(entry, "why"),
            })
            .collect();
        VerdictSources {
            ccid: strings("ccid"),
            cmnp: strings("cmnp"),
            unchanged,
        }
    }
}

/// Why the list cannot be derived on this machine (a shallow checkout, no cmnp clone): the test is then skipped.
struct Undecidable(String);

fn git(repo: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn has_commit(repo: &std::path::Path, revision: &str) -> bool {
    git(repo, &["cat-file", "-e", &format!("{revision}^{{commit}}")]).is_some()
}

/// `VERDICT_EPOCH` as the tree at `revision` declares it.
fn verdict_epoch(repo: &std::path::Path, revision: &str) -> Option<String> {
    let found = git(
        repo,
        &[
            "grep",
            "-h",
            "-E",
            "^pub const VERDICT_EPOCH: u32 = [0-9]+;",
            revision,
            "--",
            "*.rs",
        ],
    )?;
    let mut lines = found.lines();
    let line = lines.next()?;
    lines.next().is_none().then(|| line.trim().to_owned())
}

/// The cmnp revision the root manifest pins at `revision`.
fn cmnp_pin(repo: &std::path::Path, revision: &str) -> Option<String> {
    let manifest = git(repo, &["show", &format!("{revision}:Cargo.toml")])?;
    let line = manifest
        .lines()
        .find(|line| line.trim_start().starts_with("cmnp "))?;
    let pin = line.split("rev = \"").nth(1)?.get(..40)?;
    is_hex(pin, 40).then(|| pin.to_owned())
}

/// Whether a commit in `from..to` touches one of `paths` without a stated exception.
fn changed(
    repo: &std::path::Path,
    from: &str,
    to: &str,
    paths: &[String],
    unchanged: &[Unchanged],
) -> bool {
    if from == to {
        return false;
    }
    if git(repo, &["merge-base", "--is-ancestor", from, to]).is_none() {
        return true;
    }
    let mut args = vec![
        "log".to_owned(),
        "--format=commit %H".to_owned(),
        "--name-only".to_owned(),
        format!("{from}..{to}"),
        "--".to_owned(),
    ];
    args.extend(paths.iter().cloned());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some(log) = git(repo, &args) else {
        return true;
    };
    let mut commit = "";
    for line in log.lines() {
        if let Some(hash) = line.strip_prefix("commit ") {
            commit = hash;
        } else if !line.is_empty()
            && !unchanged
                .iter()
                .any(|entry| entry.commit == commit && entry.file == line)
        {
            return true;
        }
    }
    false
}

/// The earlier releases the `default` release keeps trusting, in the order the channel file names them.
fn derived_trust(
    repo: &std::path::Path,
    channel: &Value,
    sources: &VerdictSources,
    cmnp: Option<&std::path::Path>,
) -> Result<Vec<(String, String)>, Undecidable> {
    let current = channel["default"]["revision"].as_str().unwrap().to_owned();
    let mut candidates: Vec<(String, String)> = Vec::new();
    for earlier in channel["previous"].as_array().into_iter().flatten() {
        let mut entries = vec![&earlier["default"]];
        if let Some(classes) = earlier["classes"].as_object() {
            entries.extend(classes.values());
        }
        for entry in entries {
            let pair = (
                entry["revision"].as_str().unwrap_or_default().to_owned(),
                entry["sha256"].as_str().unwrap_or_default().to_owned(),
            );
            if pair.0 != current && is_hex(&pair.0, 40) && !candidates.contains(&pair) {
                candidates.push(pair);
            }
        }
    }
    for revision in std::iter::once(&current).chain(candidates.iter().map(|(revision, _)| revision))
    {
        if !has_commit(repo, revision) {
            return Err(Undecidable(format!(
                "{revision} is not in this checkout (shallow?)"
            )));
        }
    }
    let epoch = verdict_epoch(repo, &current);
    let pin = cmnp_pin(repo, &current);
    let mut trusted = Vec::new();
    for (revision, sha256) in candidates {
        if epoch.is_none() || verdict_epoch(repo, &revision) != epoch {
            continue;
        }
        if changed(repo, &revision, &current, &sources.ccid, &sources.unchanged) {
            continue;
        }
        let earlier_pin = cmnp_pin(repo, &revision);
        if earlier_pin.is_none() || pin.is_none() {
            continue;
        }
        if earlier_pin != pin {
            let (from, to) = (earlier_pin.unwrap(), pin.clone().unwrap());
            let cmnp = cmnp.ok_or_else(|| {
                Undecidable(format!(
                    "the cmnp pin moved ({from} to {to}): set CCID_CMNP_REPO"
                ))
            })?;
            for commit in [&from, &to] {
                if !has_commit(cmnp, commit) {
                    return Err(Undecidable(format!(
                        "cmnp {commit} is not in {}",
                        cmnp.display()
                    )));
                }
            }
            if changed(cmnp, &from, &to, &sources.cmnp, &sources.unchanged) {
                continue;
            }
        }
        trusted.push((revision, sha256));
    }
    Ok(trusted)
}

/// Whether `file` is a verdict source: listed itself, or under a listed directory (an entry ending in `/`).
fn is_source(sources: &[String], file: &str) -> bool {
    sources.iter().any(|source| {
        source == file || (source.ends_with('/') && file.starts_with(source.as_str()))
    })
}

/// The `"trusted"` member as the channel file writes it (two-space indent, one object per release), led by
/// `"trusted_for"`, the `default` revision it was derived for, when it names any release.
fn trusted_text(trusted: &[(String, String)], derived_for: &str) -> String {
    if trusted.is_empty() {
        return "  \"trusted\": []".to_owned();
    }
    let entries: Vec<String> = trusted
        .iter()
        .map(|(revision, sha256)| {
            format!("    {{\n      \"revision\": \"{revision}\",\n      \"sha256\": \"{sha256}\"\n    }}")
        })
        .collect();
    format!(
        "  \"trusted_for\": \"{derived_for}\",\n  \"trusted\": [\n{}\n  ]",
        entries.join(",\n")
    )
}

/// Replace the `"trusted"` member (with its `"trusted_for"`) of the channel text, or put it before `"previous"`.
fn with_trusted(text: &str, member: &str) -> String {
    if let Some(start) = text
        .find("\n  \"trusted_for\": ")
        .or_else(|| text.find("\n  \"trusted\": ["))
    {
        let rest = &text[start + 1..];
        let list = rest
            .find("  \"trusted\": [")
            .expect("trusted_for leads the trusted list");
        let end = if rest[list..].starts_with("  \"trusted\": []") {
            list + "  \"trusted\": []".len()
        } else {
            rest.find("\n  ]").expect("the trusted list closes") + "\n  ]".len()
        };
        format!("{}\n{member}{}", &text[..start], &rest[end..])
    } else {
        let at = text
            .find("\n  \"previous\": [")
            .expect("the channel has a previous list");
        format!("{}\n{member},{}", &text[..at], &text[at..])
    }
}

/// `trusted` is derived from `verdict_sources.toml`, never typed: recomputed from the history of this checkout. A shallow
/// checkout (CI) cannot decide it and skips; `CCID_BLESS_CHANNEL_TRUST=1` writes the derived list into channel.json.
#[test]
fn channel_json_trusted_is_derived_from_the_verdict_sources() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = repo.join("channel.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let channel: Value = serde_json::from_str(&text).unwrap();
    let sources =
        VerdictSources::read(&std::fs::read_to_string(repo.join("verdict_sources.toml")).unwrap());
    for entry in &sources.unchanged {
        assert!(
            is_hex(&entry.commit, 40),
            "unchanged: commit {:?}",
            entry.commit
        );
        assert!(
            is_source(&sources.ccid, &entry.file) || is_source(&sources.cmnp, &entry.file),
            "unchanged: {} is not a verdict source",
            entry.file
        );
        assert!(
            !entry.why.trim().is_empty(),
            "unchanged: {} {} says no why",
            entry.commit,
            entry.file
        );
    }
    for file in &sources.ccid {
        let path = repo.join(file);
        let exists = if file.ends_with('/') {
            path.is_dir()
        } else {
            path.is_file()
        };
        assert!(exists, "verdict source {file} does not exist");
    }
    // A list applies only to the default it was derived for; this holds without history, so a shallow checkout checks it
    // too (the binary refuses a stale list anyway).
    if channel["trusted"]
        .as_array()
        .is_some_and(|list| !list.is_empty())
    {
        assert_eq!(
            channel["trusted_for"], channel["default"]["revision"],
            "channel.json `trusted` was derived for another default: rerun with CCID_BLESS_CHANNEL_TRUST=1"
        );
    }
    let cmnp = std::env::var_os("CCID_CMNP_REPO").map(std::path::PathBuf::from);
    let trusted = match derived_trust(repo, &channel, &sources, cmnp.as_deref()) {
        Ok(trusted) => trusted,
        Err(Undecidable(why)) => {
            assert!(
                std::env::var_os("CCID_BLESS_CHANNEL_TRUST").is_none(),
                "cannot bless the trusted list: {why}"
            );
            eprintln!("trusted list not recomputed: {why}");
            return;
        }
    };
    if std::env::var_os("CCID_BLESS_CHANNEL_TRUST").is_some() {
        let current = channel["default"]["revision"].as_str().unwrap();
        let written = with_trusted(&text, &trusted_text(&trusted, current));
        serde_json::from_str::<Value>(&written).expect("the written channel file is JSON");
        std::fs::write(&path, written).unwrap();
        return;
    }
    let listed: Vec<(String, String)> = channel["trusted"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            (
                entry["revision"].as_str().unwrap_or_default().to_owned(),
                entry["sha256"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        listed, trusted,
        "channel.json `trusted` is not the list verdict_sources.toml derives: rerun with CCID_BLESS_CHANNEL_TRUST=1"
    );
}

#[test]
fn the_trusted_member_is_replaced_in_place_or_put_before_previous() {
    let bare = "{\n  \"default\": {},\n  \"previous\": [\n  ]\n}\n";
    let one = with_trusted(
        bare,
        &trusted_text(&[("a".repeat(40), "b".repeat(64))], &"1".repeat(40)),
    );
    let value: Value = serde_json::from_str(&one).unwrap();
    assert_eq!(value["trusted"][0]["revision"], "a".repeat(40));
    assert_eq!(value["trusted_for"], "1".repeat(40));
    let none = with_trusted(&one, &trusted_text(&[], &"1".repeat(40)));
    let none_value = serde_json::from_str::<Value>(&none).unwrap();
    assert_eq!(none_value["trusted"], serde_json::json!([]));
    assert!(none_value.get("trusted_for").is_none(), "{none}");
    assert_eq!(
        with_trusted(&none, &trusted_text(&[], &"1".repeat(40))),
        none
    );
    let again = with_trusted(
        &none,
        &trusted_text(&[("a".repeat(40), "b".repeat(64))], &"1".repeat(40)),
    );
    assert_eq!(again, one);
}

/// The derivation on a small history: an unchanged source keeps a release trusted; a changed source, a moved epoch or a
/// commit that is not an ancestor drops it; a stated exception for exactly that commit and file keeps it.
#[test]
fn trust_follows_the_history_of_the_verdict_sources() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run = |args: &[&str]| {
        let status = crate::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    let write = |path: &str, text: &str| {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let commit = |message: &str| {
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", message]);
        git(repo, &["rev-parse", "HEAD"]).unwrap().trim().to_owned()
    };
    run(&["init", "-q", "-b", "main"]);
    let pin = "1".repeat(40);
    write(
        "Cargo.toml",
        &format!("[dependencies]\ncmnp = {{ git = \"x\", rev = \"{pin}\" }}\n"),
    );
    write("src/key.rs", "pub const VERDICT_EPOCH: u32 = 2;\n");
    write("src/other.rs", "a\n");
    let first = commit("first");
    write("src/other.rs", "b\n");
    let second = commit("an unrelated change");
    write(
        "src/key.rs",
        "pub const VERDICT_EPOCH: u32 = 2;\n// keyed differently\n",
    );
    let third = commit("a source change");
    write("src/other.rs", "c\n");
    let fourth = commit("after");
    let sources = |unchanged: Vec<Unchanged>| VerdictSources {
        ccid: vec!["src/key.rs".to_owned()],
        cmnp: vec![],
        unchanged,
    };
    let channel = |current: &str, earlier: &[&str]| -> Value {
        let previous: Vec<Value> = earlier
            .iter()
            .map(|revision| serde_json::json!({"default": {"revision": revision, "sha256": "a".repeat(64)}}))
            .collect();
        serde_json::json!({"default": {"revision": current, "sha256": "b".repeat(64)}, "previous": previous})
    };
    let revisions = |list: Vec<(String, String)>| {
        list.into_iter()
            .map(|(revision, _)| revision)
            .collect::<Vec<_>>()
    };
    let derive = |current: &str, earlier: &[&str], unchanged: Vec<Unchanged>| {
        revisions(
            derived_trust(repo, &channel(current, earlier), &sources(unchanged), None)
                .unwrap_or_else(|_| panic!("decidable")),
        )
    };
    // Only an unrelated file changed: trusted.
    assert_eq!(
        derive(&second, &[&first], vec![]),
        std::slice::from_ref(&first)
    );
    // The source changed between them: not trusted, also for the release just before the change.
    assert_eq!(
        derive(&fourth, &[&second, &first], vec![]),
        Vec::<String>::new()
    );
    assert_eq!(
        derive(&fourth, &[&third], vec![]),
        std::slice::from_ref(&third)
    );
    // A stated exception for exactly that commit and file keeps the earlier releases trusted.
    let stated = || {
        vec![Unchanged {
            commit: third.clone(),
            file: "src/key.rs".to_owned(),
            why: "a comment".to_owned(),
        }]
    };
    assert_eq!(
        derive(&fourth, &[&second, &first], stated()),
        [second.clone(), first.clone()]
    );
    // A later release is not an ancestor of an earlier one: never trusted backwards.
    assert_eq!(derive(&first, &[&second], vec![]), Vec::<String>::new());
    // A listed directory counts with every file under it, a file added later included.
    write("src/keys/new.rs", "a\n");
    let added = commit("a new submodule");
    let in_directory = VerdictSources {
        ccid: vec!["src/keys/".to_owned()],
        cmnp: vec![],
        unchanged: vec![],
    };
    let derived = derived_trust(repo, &channel(&added, &[&fourth]), &in_directory, None)
        .unwrap_or_else(|_| panic!("decidable"));
    assert!(derived.is_empty(), "{derived:?}");
    let derived = derived_trust(repo, &channel(&added, &[&fourth]), &sources(vec![]), None)
        .unwrap_or_else(|_| panic!("decidable"));
    assert_eq!(revisions(derived), std::slice::from_ref(&fourth));
    // A moved epoch drops every earlier release, whatever is stated.
    write("src/key.rs", "pub const VERDICT_EPOCH: u32 = 3;\n");
    let fifth = commit("epoch");
    let stated_epoch = vec![Unchanged {
        commit: fifth.clone(),
        file: "src/key.rs".to_owned(),
        why: "x".to_owned(),
    }];
    assert_eq!(
        derive(&fifth, &[&fourth], stated_epoch),
        Vec::<String>::new()
    );
    // A moved cmnp pin with no cmnp clone cannot be decided.
    write(
        "Cargo.toml",
        &format!(
            "[dependencies]\ncmnp = {{ git = \"x\", rev = \"{}\" }}\n",
            "2".repeat(40)
        ),
    );
    let sixth = commit("pin");
    let fifth_trusted = derived_trust(repo, &channel(&sixth, &[&fifth]), &sources(vec![]), None);
    assert!(matches!(fifth_trusted, Err(Undecidable(why)) if why.contains("CCID_CMNP_REPO")));
    // A revision this checkout lacks cannot be decided either.
    assert!(derived_trust(
        repo,
        &channel(&sixth, &[&"9".repeat(40)]),
        &sources(vec![]),
        None
    )
    .is_err());
}
