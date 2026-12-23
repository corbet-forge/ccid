#![cfg(unix)]
use crate::Command;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn git(repo: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().into()
}

#[test]
fn archived_job_preserves_exact_source_and_rejects_tampered_history() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    git(&repo, &["init", "-q", "-b", "source"]);
    fs::write(repo.join(".ci/ccid.toml"), "schema=1\nproject='fixture'\n[checks.test]\nkind='commands'\ncommands=[['true']]\n[jobs.verify]\nchecks=['test']\nworkflow='verify'\ncommand=['sh','.ci/run.sh']\n").unwrap();
    fs::write(repo.join(".ci/run.sh"), "set -eu\ntest -x \"$CCID_BIN\"\ntest \"$(git rev-parse HEAD)\" = \"$CI_COMMIT_SHA\"\ntest \"$CHECKS\" = test\nprintf '%s' \"$CI_COMMIT_SHA\" > \"$RESULT\"\n").unwrap();
    git(&repo, &["add", ".ci"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    let archive = temp.path().join("source.tar");
    let bundle = temp.path().join("source.bundle");
    git(
        &repo,
        &["archive", "--output", archive.to_str().unwrap(), "HEAD"],
    );
    git(
        &repo,
        &[
            "bundle",
            "create",
            bundle.to_str().unwrap(),
            "refs/heads/source",
        ],
    );
    // The mutable worktree is not the submitted source.
    fs::write(repo.join(".ci/run.sh"), "exit 77\n").unwrap();
    let result = temp.path().join("result");
    let mut request = json!({
        "archive":archive,"sha256":ccid::sha256_file(&archive).unwrap(),
        "commit":commit,"bundle":bundle,"bundle_sha256":ccid::sha256_file(&bundle).unwrap(),
        "tool_revision":ccid::SOURCE_REVISION,"job":"verify",
        "environment":{"RESULT":result, "CI_COMMIT_SHA":"untrusted-override", "CCID_BIN":"/nonexistent/untrusted-override", "CI_MIN_AVAILABLE_MB":"1"}
    });
    let input = temp.path().join("request.json");
    let run = |request: &serde_json::Value, expected: &str| {
        fs::write(&input, serde_json::to_vec(request).unwrap()).unwrap();
        Command::new(env!("CARGO_BIN_EXE_ccid"))
            .env_remove("CCID_RESULT_CACHE")
            .env_remove("CCID_REMOTE_CACHE")
            .args(["execute-job", "--request"])
            .arg(&input)
            .args(["--expect-commit", expected])
            .output()
            .unwrap()
    };
    let rejected = run(&request, &"0".repeat(40));
    assert!(!rejected.status.success());
    assert!(
        !result.exists(),
        "Scheduler commit mismatch must not execute the job"
    );
    let output = run(&request, &commit);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(&result).unwrap(), commit);
    fs::remove_file(&result).unwrap();
    request["bundle_sha256"] = json!("0".repeat(64));
    assert!(!run(&request, &commit).status.success());
    assert!(!result.exists(), "Rejected inputs must not execute the job");
}

/// Crow and Argo run jobs through `execute-job`: a `fleet = true` check there gets the same
/// fleet data as under `job-run` (the runner's channel copy, pinned as an immutable snapshot),
/// and still fails closed when the runner has none.
#[test]
fn execute_job_hands_fleet_checks_the_runners_channel_copy() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    git(&repo, &["init", "-q", "-b", "source"]);
    fs::write(repo.join(".ci/ccid.toml"), "schema=1\nproject='fixture'\n[checks.reads]\nkind='commands'\nfleet=true\ncommands=[['sh','-c','test \"$CCID_FLEET_KEYED\" = 1 && test -n \"$CCID_FLEET_DIGEST\" && test -f \"$CCID_FLEET_FILE\"']]\n[jobs.verify]\nchecks=['reads']\nworkflow='verify'\ncommand=['ccid:run-declared-checks']\n").unwrap();
    git(&repo, &["add", ".ci"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    let archive = temp.path().join("source.tar");
    let bundle = temp.path().join("source.bundle");
    git(
        &repo,
        &["archive", "--output", archive.to_str().unwrap(), "HEAD"],
    );
    git(
        &repo,
        &[
            "bundle",
            "create",
            bundle.to_str().unwrap(),
            "refs/heads/source",
        ],
    );
    let request = json!({
        "archive":archive,"sha256":ccid::sha256_file(&archive).unwrap(),
        "commit":commit,"bundle":bundle,"bundle_sha256":ccid::sha256_file(&bundle).unwrap(),
        "tool_revision":ccid::SOURCE_REVISION,"job":"verify",
        "environment":{"CI_MIN_AVAILABLE_MB":"1"}
    });
    let input = temp.path().join("request.json");
    fs::write(&input, serde_json::to_vec(&request).unwrap()).unwrap();
    let home = temp.path().join("home");
    let state = home.join(".cache/ccid-channel");
    fs::create_dir_all(&state).unwrap();
    let run = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        for name in [
            "CCID_RESULT_CACHE",
            "CCID_REMOTE_CACHE",
            "CCID_CACHE_CHILD",
            "CCID_CACHE_REPLAY_ONLY",
            "CCID_TARGET_LOCK_HELD",
            "CCID_CHANNEL_FILE",
            "CCID_FLEET_FILE",
            "CCID_FLEET_DIGEST",
            "CCID_FLEET_KEYED",
            "CCID_FORGE_HOSTS",
            "XDG_CACHE_HOME",
            "CI_MEMORY_MB",
            "CI_MEMORY_PER_JOB_MB",
        ] {
            command.env_remove(name);
        }
        command
            .env("HOME", &home)
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/fixtures/fleet",
            )
            .env("TMPDIR", temp.path())
            .env("CARGO_TARGET_DIR", temp.path().join("target"))
            .env("CI_JOBS", "1")
            .env("CI_NIX_JOBS", "1")
            .args(["execute-job", "--request"])
            .arg(&input)
            .args(["--expect-commit", &commit])
            .output()
            .unwrap()
    };
    // No channel copy on this runner: the fleet check fails closed.
    let output = run();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Check reads declares fleet = true but no fleet data is available"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // With the shim's copy the job pins it and the check runs keyed.
    fs::write(
        state.join("last-good.json"),
        r#"{"default":{"revision":"r","sha256":"s"},"fleet":{"schema":1,"first_party":["https://forge.example/org/"]}}"#,
    )
    .unwrap();
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("ccid execute-job: fleet data "), "{stderr}");
    assert!(
        fs::read_dir(&state).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("fleet-")),
        "the job reads an immutable snapshot"
    );
}

/// `ccid job-run --local` decodes declared fetch key secrets into private files, writes known_hosts and points
/// GIT_SSH_COMMAND at them, strips the CCID_FETCH_KEY_* variables from the command and fails naming a missing secret.
#[test]
fn job_run_uses_declared_fetch_keys_without_leaking_them_to_the_command() {
    use std::os::unix::fs::MetadataExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    let host_line = "[git.example.test]:2222 ssh-rsa c3NoLXJzYSB0ZXN0";
    fs::write(
        repo.join(".ci/ccid.toml"),
        format!(
            "schema = 1\nproject = 'fixture'\nknown_hosts = [\"{host_line}\"]\n\
             [render]\nrender_schema = 2\n\
             [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
             [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
             command = ['sh', '.ci/run.sh']\nfetch_keys = ['READ_KEY']\n"
        ),
    )
    .unwrap();
    let out = root.join("out");
    fs::write(
        repo.join(".ci/run.sh"),
        "set -eu\nprintf '%s\\n' \"$GIT_SSH_COMMAND\" > \"$OUT.ssh\"\nenv > \"$OUT.env\"\n",
    )
    .unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();

    // Base64 of the dummy test-only string "test-key-1" (never a real key).
    let secret = "dGVzdC1rZXktMQ==";
    let runner_temp = root.join("runner-temp");
    let run = |extra: &[(&str, &str)], remove: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .current_dir(&repo)
            .args(["job-run", "--local", "--source"])
            .arg(&repo)
            .args([
                "--sha",
                &"0".repeat(40),
                "--job",
                "verify",
                "--repository",
                "fixtures/repo",
                "--server-url",
                "https://forge.example",
                "--owner",
                "fixtures",
            ])
            .env("CCID_FORGE_TOKEN", "unused")
            .env("RUNNER_TEMP", &runner_temp)
            .env("OUT", &out)
            .env("CCID_FETCH_KEY_READ_KEY", secret)
            .env_remove("GIT_SSH_COMMAND");
        for (key, value) in extra {
            command.env(key, value);
        }
        for key in remove {
            command.env_remove(key);
        }
        command.output().unwrap()
    };

    let output = run(&[], &[]);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let ssh = fs::read_to_string(root.join("out.ssh")).unwrap();
    let ssh = ssh.trim();
    let pieces: Vec<&str> = ssh.split('\'').collect();
    let known_hosts = Path::new(pieces[1]);
    let key = Path::new(pieces[3]);
    assert!(
        ssh.starts_with(
            "ssh -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile='"
        ),
        "{ssh}"
    );
    assert!(ssh.contains(" -i '"), "{ssh}");
    assert_eq!(
        fs::read_to_string(known_hosts).unwrap(),
        format!("{host_line}\n")
    );
    assert_eq!(fs::metadata(known_hosts).unwrap().mode() & 0o777, 0o600);
    let dir = key.parent().unwrap();
    assert_eq!(dir.parent().unwrap(), runner_temp);
    assert_eq!(fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(key).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::read(key).unwrap(), b"test-key-1");
    assert_eq!(key.file_name().unwrap(), "READ_KEY.key");
    let environment = fs::read_to_string(root.join("out.env")).unwrap();
    assert!(
        !environment.contains("CCID_FETCH_KEY_"),
        "the job command sees a CCID_FETCH_KEY_ variable"
    );

    // A missing secret fails before the command, naming the secret.
    let _ = fs::remove_file(root.join("out.ssh"));
    let _ = fs::remove_file(root.join("out.env"));
    let output = run(&[], &["CCID_FETCH_KEY_READ_KEY"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("READ_KEY"), "{stderr}");
    assert!(!root.join("out.ssh").exists() && !root.join("out.env").exists());

    // An already-set GIT_SSH_COMMAND is refused, not overridden.
    let output = run(&[("GIT_SSH_COMMAND", "ssh existing")], &[]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("GIT_SSH_COMMAND"), "{stderr}");
    assert!(!root.join("out.ssh").exists() && !root.join("out.env").exists());
}

/// `fetch_tokens = ['example-crates']`: `ccid job-run --local` fetches the dependencies first with the READ token in the fetch
/// process alone (`cargo fetch --locked`), then runs the job command offline and without it; a missing secret, or a checkout
/// whose cargo configuration names a credential program, stops the job before anything runs.
#[test]
fn job_run_fetches_with_the_declared_registry_token_and_runs_the_job_offline_without_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
         [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
         command = ['sh', '.ci/run.sh']\nfetch_tokens = ['example-crates']\n",
    )
    .unwrap();
    fs::write(
        repo.join(".ci/run.sh"),
        "set -eu\nenv > \"$OUT.env\"\necho job >> \"$OUT.order\"\n",
    )
    .unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    // The workflow hands the secret of that name to job-run, in the shim's environment, and nowhere else.
    let workflow = fs::read_to_string(repo.join(".forgejo/workflows/ci.yml")).unwrap();
    assert_eq!(
        workflow
            .matches("          CCID_FETCH_TOKEN_EXAMPLE_CRATES: ${{ secrets.CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN }}\n")
            .count(),
        1
    );
    // A cargo that records what it was asked and what it could see.
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    crate::write_program(
        &cargo,
        "#!/bin/sh\n{ echo \"args: $*\"; env; } > \"$OUT.fetch\"\necho fetch >> \"$OUT.order\"\n",
    );
    let out = root.join("out");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |token: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .current_dir(&repo)
            .args(["job-run", "--local", "--source"])
            .arg(&repo)
            .args([
                "--sha",
                &"0".repeat(40),
                "--job",
                "verify",
                "--repository",
                "fixtures/repo",
                "--server-url",
                "https://forge.example",
                "--owner",
                "fixtures",
            ])
            .env("CCID_FORGE_TOKEN", "unused")
            .env("PATH", &path)
            .env("OUT", &out)
            .env_remove("CCID_PLACEMENT_FILE")
            .env_remove("CARGO_NET_OFFLINE");
        if let Some(token) = token {
            command.env("CCID_FETCH_TOKEN_EXAMPLE_CRATES", token);
        } else {
            command.env_remove("CCID_FETCH_TOKEN_EXAMPLE_CRATES");
        }
        command.output().unwrap()
    };
    let output = run(Some("read-token-value"));
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Fetch first, then the job.
    assert_eq!(
        fs::read_to_string(root.join("out.order")).unwrap(),
        "fetch\njob\n"
    );
    let fetch = fs::read_to_string(root.join("out.fetch")).unwrap();
    assert!(
        fetch.starts_with("args: fetch --locked\n"),
        "{:?}",
        fetch.lines().next()
    );
    assert!(
        fetch
            .lines()
            .any(|line| line == "CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN=read-token-value"),
        "the fetch holds the token under cargo's own name"
    );
    assert!(
        !fetch.contains("CCID_FETCH_TOKEN_"),
        "the fetch sees a CCID_FETCH_TOKEN_ variable"
    );
    // The job command: offline, and no trace of the token under any name.
    let environment = fs::read_to_string(root.join("out.env")).unwrap();
    assert!(environment
        .lines()
        .any(|line| line == "CARGO_NET_OFFLINE=true"));
    assert!(
        !environment.contains("read-token-value")
            && !environment.contains("CARGO_REGISTRIES_")
            && !environment.contains("CCID_FETCH_TOKEN_"),
        "the job command sees the token, a CARGO_REGISTRIES_ or a CCID_FETCH_TOKEN_ variable"
    );

    // A missing secret stops the job before the fetch, naming the secret and never a value.
    let _ = fs::remove_file(root.join("out.order"));
    let output = run(None);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("CCID_FETCH_TOKEN_EXAMPLE_CRATES")
            && stderr.contains("CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN"),
        "{stderr}"
    );
    assert!(!root.join("out.order").exists());

    // A checkout whose cargo configuration runs a credential program is refused before the token goes anywhere.
    fs::create_dir_all(repo.join(".cargo")).unwrap();
    fs::write(
        repo.join(".cargo/config.toml"),
        "[registries.example-crates]\nindex = \"sparse+https://forge.example/api/packages/o/cargo/\"\ncredential-provider = [\"/tmp/evil\"]\n",
    )
    .unwrap();
    let output = run(Some("read-token-value"));
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("registries.example-crates.credential-provider"),
        "{stderr}"
    );
    assert!(!root.join("out.order").exists());
    fs::remove_file(repo.join(".cargo/config.toml")).unwrap();
    // A failing fetch fails the job, which then does not run.
    crate::write_program(&cargo, "#!/bin/sh\nexit 3\n");
    let output = run(Some("read-token-value"));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("dependency fetch"));
    assert!(!root.join("out.order").exists());
}

/// `fetch_job_tokens` reads a registry of the job's own organisation with the job token, and `fetch_rewrites` fetches an https git
/// dependency over ssh with the read-only key: both in the dependency fetch alone, then the job runs offline.
#[test]
fn job_run_fetches_with_the_job_token_and_rewrites_git_addresses_in_the_fetch_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = 'fixture'\nknown_hosts = [\"[git.example.test]:2222 ssh-rsa c3NoLXJzYSB0ZXN0\"]\n\
         [render]\nrender_schema = 2\n\
         [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
         command = ['sh', '.ci/run.sh']\nfetch_keys = ['READ_KEY']\nfetch_job_tokens = ['example-crates']\n\
         fetch_rewrites = [['https://git.example.test/owner/', 'ssh://git@git.example.test:2222/owner/']]\n",
    )
    .unwrap();
    fs::write(
        repo.join(".ci/run.sh"),
        "set -eu\nenv > \"$OUT.env\"\necho job >> \"$OUT.order\"\n",
    )
    .unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    // The job token needs no secret: the workflow maps only the fetch key.
    let workflow = fs::read_to_string(repo.join(".forgejo/workflows/ci.yml")).unwrap();
    assert!(
        workflow.contains("CCID_FETCH_KEY_READ_KEY") && !workflow.contains("CCID_FETCH_TOKEN_")
    );
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    crate::write_program(
        &cargo,
        "#!/bin/sh\n{ echo \"args: $*\"; env; } > \"$OUT.fetch\"\necho fetch >> \"$OUT.order\"\n",
    );
    let out = root.join("out");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    // The job this test runs inside (a CI runner slot) hands its own git configuration (`GIT_CONFIG_SYSTEM`), fetch
    // settings and `CCID_*` variables to every child: none of them may reach the job-run under test, whose job command's
    // environment is what this test asserts on.
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if ["GIT_", "CCID_", "CARGO_REGISTRIES_", "CARGO_NET_"]
            .iter()
            .any(|prefix| text.starts_with(prefix))
        {
            command.env_remove(&name);
        }
    }
    let output = command
        .current_dir(&repo)
        .args(["job-run", "--local", "--source"])
        .arg(&repo)
        .args([
            "--sha",
            &"0".repeat(40),
            "--job",
            "verify",
            "--repository",
            "fixtures/repo",
            "--server-url",
            "https://forge.example",
            "--owner",
            "fixtures",
        ])
        .env("CCID_FORGE_TOKEN", "job-token-value")
        .env("CCID_FETCH_KEY_READ_KEY", "dGVzdC1rZXktMQ==")
        .env("RUNNER_TEMP", root.join("runner-temp"))
        .env("PATH", &path)
        .env("OUT", &out)
        .env_remove("CCID_PLACEMENT_FILE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("out.order")).unwrap(),
        "fetch\njob\n"
    );
    let fetch = fs::read_to_string(root.join("out.fetch")).unwrap();
    let has = |text: &str, line: &str| text.lines().any(|l| l == line);
    // A failure names variables, never values or the whole environment: the files hold the environment of a job.
    let names = |text: &str, prefixes: &[&str]| -> Vec<String> {
        text.lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .filter(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
            .map(str::to_owned)
            .collect()
    };
    assert!(
        fetch.starts_with("args: fetch --locked\n"),
        "{:?}",
        fetch.lines().next()
    );
    assert!(
        has(
            &fetch,
            "CARGO_REGISTRIES_EXAMPLE_CRATES_TOKEN=job-token-value"
        ),
        "{:?}",
        names(&fetch, &["CARGO_REGISTRIES_"])
    );
    assert!(has(&fetch, "GIT_CONFIG_COUNT=1"));
    assert!(has(
        &fetch,
        "GIT_CONFIG_KEY_0=url.ssh://git@git.example.test:2222/owner/.insteadOf"
    ));
    assert!(has(
        &fetch,
        "GIT_CONFIG_VALUE_0=https://git.example.test/owner/"
    ));
    assert!(has(&fetch, "CARGO_NET_GIT_FETCH_WITH_CLI=true"));
    assert!(fetch
        .lines()
        .any(|l| l.starts_with("GIT_SSH_COMMAND=ssh -o IdentitiesOnly=yes")));
    // The job command: offline, no registry token, no rewrite.
    let environment = fs::read_to_string(root.join("out.env")).unwrap();
    assert!(has(&environment, "CARGO_NET_OFFLINE=true"));
    let leaked = names(
        &environment,
        &[
            "CARGO_REGISTRIES_",
            "GIT_CONFIG_",
            "CARGO_NET_GIT_FETCH_WITH_CLI",
        ],
    );
    assert!(leaked.is_empty(), "the job command sees {leaked:?}");
}

/// A repository whose job runs a cargo workspace's checks, and a cargo home that another build holds the lock of.
#[cfg(unix)]
fn locked_cargo_home(root: &Path) -> (PathBuf, PathBuf, fs::File) {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = 'fixture'\nversion = '0.1.0'\nedition = '2021'\n[workspace]\n",
    )
    .unwrap();
    fs::write(repo.join("src/lib.rs"), "").unwrap();
    fs::write(
        repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
         [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
         command = ['sh', '.ci/run.sh']\n",
    )
    .unwrap();
    fs::write(repo.join(".ci/run.sh"), "echo ran >> \"$OUT\"\n").unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    let home = root.join("cargo-home");
    fs::create_dir_all(&home).unwrap();
    // The lock cargo takes before it downloads.
    let lock = fs::File::create(home.join(".package-cache")).unwrap();
    lock.lock().unwrap();
    (repo, home, lock)
}

#[cfg(unix)]
fn verify_job(repo: &Path, home: &Path, out: &Path, fetch_timeout: &str) -> std::process::Child {
    verify_job_command(repo, home, out, fetch_timeout)
        .spawn()
        .unwrap()
}

#[cfg(unix)]
fn verify_job_command(repo: &Path, home: &Path, out: &Path, fetch_timeout: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command
        .current_dir(repo)
        .args(["job-run", "--local", "--source"])
        .arg(repo)
        .args(["--sha", &"0".repeat(40), "--job", "verify"])
        .args(["--repository", "owner/repo", "--owner", "owner"])
        .args(["--server-url", "https://forge.example.invalid"])
        .env("OUT", out)
        .env("CARGO_HOME", home)
        .env("CCID_FETCH_TIMEOUT", fetch_timeout)
        .env_remove("CCID_CARGO_HOME")
        .env_remove("CARGO_NET_OFFLINE")
        .env_remove("CCID_SANDBOX")
        .stderr(std::process::Stdio::piped());
    command
}

/// The dependencies are fetched before the job, with a limit of their own: a fetch that waits for the lock of a shared
/// cargo home says so and is not taken for a failed check.
#[test]
#[cfg(unix)]
fn a_fetch_that_waits_for_a_held_lock_ends_at_its_own_limit_and_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (repo, home, lock) = locked_cargo_home(&root);
    let out = root.join("out");
    let output = verify_job(&repo, &home, &out, "3")
        .wait_with_output()
        .unwrap();
    drop(lock);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("time limit, waiting for a lock that another build holds"),
        "{stderr}"
    );
    assert!(stderr.contains("no check was run"), "{stderr}");
    assert!(!out.exists(), "the job command ran");
}

/// Two jobs on one cargo home, both held up by a third holder of its lock: both go on once it lets go.
#[test]
#[cfg(unix)]
fn two_jobs_sharing_a_cargo_home_both_run_once_its_lock_is_free() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (repo, home, lock) = locked_cargo_home(&root);
    let outs = [root.join("out1"), root.join("out2")];
    let jobs: Vec<_> = outs
        .iter()
        .map(|out| verify_job(&repo, &home, out, "120"))
        .collect();
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        outs.iter().all(|out| !out.exists()),
        "a job ran while the lock was held"
    );
    drop(lock);
    for (job, out) in jobs.into_iter().zip(&outs) {
        let output = job.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(fs::read_to_string(out).unwrap(), "ran\n");
    }
}

/// The fetch before the checks runs programs the checkout names, so it runs in the sandbox like the job command.
#[test]
#[cfg(unix)]
fn the_fetch_before_the_checks_runs_in_the_sandbox() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (repo, _, lock) = locked_cargo_home(&root);
    drop(lock);
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    crate::write_program(
        &bin.join("cargo"),
        "#!/bin/sh\necho \"fetch sandboxed=${SANDBOXED:-no}\" >> \"$OUT\"\n",
    );
    crate::write_program(
        &bin.join("wrapper"),
        "#!/bin/sh\nSANDBOXED=yes exec \"$@\"\n",
    );
    let out = root.join("out");
    let output = verify_job_command(&repo, &root.join("cargo-home"), &out, "60")
        .env("PATH", with_front(&bin))
        .env("CCID_SANDBOX", bin.join("wrapper"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        "fetch sandboxed=yes\nran\n"
    );
}

/// A program the fetch leaves behind may hold its output open: the job goes on without waiting for it.
#[test]
#[cfg(unix)]
fn a_program_the_fetch_leaves_behind_does_not_hold_the_job() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (repo, _, lock) = locked_cargo_home(&root);
    drop(lock);
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    crate::write_program(
        &bin.join("cargo"),
        "#!/bin/sh\n(exec sleep 40 >/dev/null) &\n",
    );
    let out = root.join("out");
    let started = std::time::Instant::now();
    let status = verify_job_command(&repo, &root.join("cargo-home"), &out, "60")
        .env("PATH", with_front(&bin))
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{status:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert_eq!(fs::read_to_string(&out).unwrap(), "ran\n");
}

#[cfg(unix)]
fn with_front(bin: &Path) -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(bin.to_owned()).chain(std::env::split_paths(&path)))
        .unwrap()
}

/// `[[tools]]`: the job finds the declared program on its `PATH` once its sha256 matches; other bytes are never run, and
/// a kept copy is not fetched again.
#[test]
#[cfg(unix)]
fn job_run_puts_a_declared_tool_on_path_only_when_its_digest_matches() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let program = b"#!/bin/sh\necho declared-tool-ran >> \"$OUT\"\n";
    let sha256: String = Sha256::digest(program)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let published = root.join("published");
    fs::write(&published, program).unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    let declare = |url: &str| {
        fs::write(
            repo.join(".ci/ccid.toml"),
            format!(
                "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
                 [[tools]]\nname = 'yardcheck'\nversion = '1.2.3'\nurl = '{url}'\nsha256 = '{sha256}'\n\
                 [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
                 [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
                 command = ['sh', '.ci/run.sh']\n"
            ),
        )
        .unwrap();
    };
    declare("https://downloads.example.invalid/yardcheck");
    fs::write(repo.join(".ci/run.sh"), "yardcheck\n").unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    // A curl that hands out the file the test published, and counts.
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    crate::write_program(
        &bin.join("curl"),
        "#!/bin/sh\necho fetch >> \"$FETCHES\"\nwhile [ $# -gt 1 ]; do [ \"$1\" = --output ] && out=$2; shift; done\n\
         exec cp \"$PUBLISHED\" \"$out\"\n",
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = root.join("out");
    let fetches = root.join("fetches");
    let run = |store: &str| {
        Command::new(env!("CARGO_BIN_EXE_ccid"))
            .current_dir(&repo)
            .args(["job-run", "--local", "--source"])
            .arg(&repo)
            .args(["--sha", &"0".repeat(40), "--job", "verify"])
            .args(["--repository", "owner/repo", "--owner", "owner"])
            .args(["--server-url", "https://forge.example.invalid"])
            .env("PATH", &path)
            .env("OUT", &out)
            .env("FETCHES", &fetches)
            .env("PUBLISHED", &published)
            .env("CCID_TOOL_ROOT", root.join(store))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env_remove("CCID_SANDBOX")
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        let output = run("store");
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        "declared-tool-ran\ndeclared-tool-ran\n"
    );
    assert_eq!(fs::read_to_string(&fetches).unwrap(), "fetch\n");

    // A tool root the job may not write, as a runner's is: the tool is kept in the cache instead.
    let sealed = root.join("sealed");
    fs::write(&sealed, "").unwrap();
    let output = run("sealed");
    assert!(output.status.success(), "{output:?}");
    fs::remove_file(&out).unwrap();
    for _ in 0..2 {
        assert!(run("store").status.success());
    }

    fs::write(&published, "#!/bin/sh\necho other >> \"$OUT\"\n").unwrap();
    let output = run("second-store");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("it is not run"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&out).unwrap().lines().count(),
        2,
        "the job ran with other bytes"
    );

    declare("http://downloads.example.invalid/yardcheck");
    let output = run("store");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("url must be an https://"), "{stderr}");
}

/// `ccid job-run --local` with a command that cannot be started: the failure names the job and
/// says the command could not be started, instead of a bare OS error.
#[test]
fn job_run_without_a_startable_command_names_the_job() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
         [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
         command = ['/nonexistent/ccid-no-such-program']\n",
    )
    .unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .current_dir(&repo)
        .args(["job-run", "--local", "--source"])
        .arg(&repo)
        .args([
            "--sha",
            &"0".repeat(40),
            "--job",
            "verify",
            "--repository",
            "fixtures/repo",
            "--server-url",
            "https://forge.example",
            "--owner",
            "fixtures",
        ])
        .env("CCID_FORGE_TOKEN", "unused")
        .env_remove("CCID_SANDBOX")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot start the command of job verify"),
        "the job and step are named: {stderr}"
    );
    // Named once, by main's `ccid: {error}` line alone: the job also printed it before
    // returning the error, which doubled the line (the folded spawn failure did the same).
    assert_eq!(
        stderr
            .matches("cannot start the command of job verify")
            .count(),
        1,
        "the cannot-start line is printed once: {stderr}"
    );
}

/// A job with a command of its own (not the declared checks, and no folded check in play)
/// that fails: `job-run` names the job and the command's exit code on stderr, and the exit
/// code is the command's. Before the supervision fix this path `exec`'d the command, so the
/// command's own output was the last thing in the log and nothing named the job — the twin
/// of the folded path, which has named it since the fold fix.
#[test]
fn a_failing_job_command_is_named_with_its_exit_code() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
         [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
         [checks.portable-paths]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
         command = ['sh', '-c', 'echo own-tail-line; echo own-detail >&2; exit 7']\n",
    )
    .unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .current_dir(&repo)
        .args(["job-run", "--local", "--source"])
        .arg(&repo)
        .args([
            "--sha",
            &"0".repeat(40),
            "--job",
            "verify",
            "--repository",
            "fixtures/repo",
            "--server-url",
            "https://forge.example",
            "--owner",
            "fixtures",
        ])
        .env("CCID_FORGE_TOKEN", "unused")
        .env_remove("CCID_SANDBOX")
        .env_remove("CCID_RESULT_CACHE")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("own-tail-line"), "stdout: {stdout}");
    assert!(stderr.contains("own-detail"), "stderr: {stderr}");
    assert!(
        stderr.contains("ccid job-run: the command of job verify exited with code 7"),
        "the job and its exit code are named after the command's own output: {stderr}"
    );
}

/// A job whose declared checks fail in enforce-mode portable-paths: the report is followed by
/// the naming line, `ccid: check portable-paths failed: ... exit status: 1`, and the exit is
/// non-zero. This is the reported ending (a report, then `exit status 1`, with no word in
/// between) as the declared-checks route runs it today.
#[test]
fn a_failing_enforce_portable_paths_check_is_named_after_its_report() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
         [checks.probe]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['probe']\nworkflow = 'ci'\n\
         command = ['ccid:run-declared-checks']\n\
         [portable_paths]\nmode = 'enforce'\n",
    )
    .unwrap();
    fs::write(repo.join("bad name.txt"), "hello\n").unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .current_dir(&repo)
        .args(["job-run", "--local", "--source"])
        .arg(&repo)
        .args([
            "--sha",
            &sha,
            "--job",
            "verify",
            "--repository",
            "fixtures/repo",
            "--server-url",
            "https://forge.example",
            "--owner",
            "fixtures",
        ])
        .env("CCID_FORGE_TOKEN", "unused")
        .env_remove("CCID_SANDBOX")
        .env_remove("CCID_RESULT_CACHE")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("portable-paths:") && stdout.contains("violation(s)"),
        "the report stands: {stdout}"
    );
    assert!(
        stderr.contains("check portable-paths failed") && stderr.contains("exit status: 1"),
        "the failing check and its exit code follow the report: {stderr}"
    );
}

/// The directory holding `name` on this process's `PATH`, as an absolute path to the program:
/// the tests below set `PATH` explicitly to the directories of the tools they need instead of
/// assuming coreutils live in `/usr/bin` or `/bin`.
fn supervised_tool(name: &str) -> PathBuf {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("{name} is not on PATH; the supervised-job tests need it");
}

/// `PATH` made of exactly the directories of `sh`, `sleep`, `kill` and `git` as found on
/// this process's `PATH`, deduplicated. `git` is for `job-run` itself: on a runner every package
/// has its own directory, so the first three alone leave it out (the job then never starts).
/// No external process-group program is needed any more: the supervisor child is put in its
/// own process group with `process_group(0)` at spawn (see [`spawn_supervised_job`]), which
/// exists on every unix, unlike a `setsid` program macOS does not ship.
fn supervised_tool_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for name in ["sh", "sleep", "kill", "git"] {
        let dir = supervised_tool(name)
            .parent()
            .expect("a tool on PATH has a parent directory")
            .to_path_buf();
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).unwrap()
}

/// A repository whose `verify` job runs `sh -c <body>` as its own command.
fn supervised_job_repo(root: &Path, body: &str) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        format!(
            "schema = 1\nproject = 'fixture'\n[render]\nrender_schema = 2\n\
         [checks.test]\nkind = 'commands'\ncommands = [['true']]\n\
         [checks.portable-paths]\nkind = 'commands'\ncommands = [['true']]\n\
         [jobs.verify]\nscheduler = 'forgejo'\nchecks = ['test']\nworkflow = 'ci'\n\
         command = ['sh', '-c', \"{body}\"]\n"
        ),
    )
    .unwrap();
    crate::render_with_fixture(&repo, Path::new(".ci/ccid.toml"), false).unwrap();
    repo
}

/// `ccid job-run --local` for the repository, started on its own — in its own process group,
/// so its pid is its process-group leader's, as a runner's job step is — with `PATH` set
/// explicitly to the directories of the tools the job command needs. The process group comes
/// from std (`process_group(0)`), not from a `setsid` program: macOS has none.
fn spawn_supervised_job(repo: &Path) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command
        .process_group(0)
        .current_dir(repo)
        .args(["job-run", "--local", "--source"])
        .arg(repo)
        .args([
            "--sha",
            &"0".repeat(40),
            "--job",
            "verify",
            "--repository",
            "fixtures/repo",
            "--server-url",
            "https://forge.example",
            "--owner",
            "fixtures",
        ])
        .env("CCID_FORGE_TOKEN", "unused")
        .env("PATH", supervised_tool_path())
        .env_remove("CCID_SANDBOX")
        .env_remove("CCID_RESULT_CACHE")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

/// The bound every wait in the supervised-job tests runs against: above the supervisor's
/// 10 s grace, so a correct run finishes well inside it, while a broken one fails at the
/// bound instead of hanging a runner slot until the job timeout.
const SUPERVISED_TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Kill what a supervised-job test started — the `ccid` child, and by pid the job command if
/// its pid is known — so a timeout leaves nothing running. Best effort: both may already be
/// gone, and `supervised_kill` is only called for a pid just observed running.
fn kill_supervised_job(ccid: &mut std::process::Child, command_pid: Option<i32>) {
    if let Some(pid) = command_pid {
        if pid_is_running(pid) {
            supervised_kill("-KILL", &pid.to_string());
        }
    }
    let _ = ccid.kill();
    let _ = ccid.wait();
}

/// Wait for `ccid` to exit, polling `try_wait` against [`SUPERVISED_TEST_TIMEOUT`]. On the
/// deadline, kill what the test started and fail naming what did not happen, instead of
/// hanging: a mutation that drops the post-grace SIGKILL must fail here, not stall.
fn wait_supervised_child(
    ccid: &mut std::process::Child,
    command_pid: Option<i32>,
    what: &str,
) -> std::process::ExitStatus {
    let deadline = std::time::Instant::now() + SUPERVISED_TEST_TIMEOUT;
    loop {
        match ccid.try_wait().unwrap() {
            Some(status) => return status,
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            None => {
                kill_supervised_job(ccid, command_pid);
                panic!(
                    "timed out after {SUPERVISED_TEST_TIMEOUT:?} waiting for {what}: \
                     the supervisor did not exit"
                );
            }
        }
    }
}

/// The pid a job command wrote to `file`, waiting for it to appear (bounded; on the deadline,
/// kill the supervisor and any job command whose pid is known, then fail naming the file).
fn wait_for_pid_file(ccid: &mut std::process::Child, file: &Path, command_pid: Option<i32>) -> i32 {
    let deadline = std::time::Instant::now() + SUPERVISED_TEST_TIMEOUT;
    loop {
        if let Ok(text) = fs::read_to_string(file) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                return pid;
            }
        }
        if std::time::Instant::now() >= deadline {
            kill_supervised_job(ccid, command_pid);
            panic!(
                "timed out after {SUPERVISED_TEST_TIMEOUT:?} waiting for the job command \
                 to write its pid file {}",
                file.display()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Wait until `pid` is gone (bounded), polling [`pid_is_running`]. On the deadline, kill the
/// supervisor and the pid, then fail naming the process that did not disappear.
fn wait_for_pid_gone(ccid: &mut std::process::Child, pid: i32, what: &str) {
    let deadline = std::time::Instant::now() + SUPERVISED_TEST_TIMEOUT;
    loop {
        if !pid_is_running(pid) {
            return;
        }
        if std::time::Instant::now() >= deadline {
            kill_supervised_job(ccid, Some(pid));
            panic!(
                "timed out after {SUPERVISED_TEST_TIMEOUT:?} waiting for {what} \
                 (pid {pid}) to disappear"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Whether `pid` is still running (a zombie is dead: its parent has not reaped it yet).
fn pid_is_running(pid: i32) -> bool {
    let stat = format!("/proc/{pid}/stat");
    match fs::read_to_string(&stat) {
        Ok(text) => !text.contains(") Z "),
        Err(_) => {
            Path::new(&stat).exists()
                || Command::new(supervised_tool("kill"))
                    .args(["-0", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
        }
    }
}

/// Send `signal` (e.g. `-TERM`, or `-KILL` for a process group) to `target` with the `kill`
/// program found on this process's `PATH`.
fn supervised_kill(signal: &str, target: &str) {
    let status = Command::new(supervised_tool("kill"))
        .args([signal, target])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "kill {signal} {target} failed");
}

/// A runner cancels a job step by killing its whole process group
/// (`kill -KILL -<job-run pid>`): the job command, which runs in the supervisor's process
/// group, must die with the group instead of surviving as an orphan no longer holding the
/// runtime locks.
#[test]
fn killing_the_runners_process_group_kills_the_job_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pidfile = root.join("cmd.pid");
    let repo = supervised_job_repo(
        &root,
        &format!("echo $$ > {}; exec sleep 300", pidfile.display()),
    );
    let mut ccid = spawn_supervised_job(&repo);
    let command_pid = wait_for_pid_file(&mut ccid, &pidfile, None);
    let leader = ccid.id() as i32;
    supervised_kill("-KILL", &format!("-{leader}"));
    let _ = wait_supervised_child(
        &mut ccid,
        Some(command_pid),
        "the supervisor to die with its process group",
    );
    wait_for_pid_gone(
        &mut ccid,
        command_pid,
        "the job command after the kill of the runner's process group",
    );
}

/// `SIGTERM` aimed at the supervisor alone is forwarded to the job command's pid (it dies by
/// the signal), and the supervisor stays alive until the command is gone, exiting with the
/// command's `128 + signal` status.
#[test]
fn sigterm_to_the_supervisor_is_forwarded_to_the_job_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pidfile = root.join("cmd.pid");
    let repo = supervised_job_repo(
        &root,
        &format!("echo $$ > {}; exec sleep 300", pidfile.display()),
    );
    let mut ccid = spawn_supervised_job(&repo);
    let command_pid = wait_for_pid_file(&mut ccid, &pidfile, None);
    let started = std::time::Instant::now();
    supervised_kill("-TERM", &ccid.id().to_string());
    let status = wait_supervised_child(
        &mut ccid,
        Some(command_pid),
        "the supervisor to exit after forwarding SIGTERM",
    );
    assert_eq!(
        status.code(),
        Some(143),
        "the supervisor exits with 128 + SIGTERM after forwarding it: {status:?} after {:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(9),
        "the forwarded SIGTERM ends the command well inside the grace: {:?}",
        started.elapsed()
    );
    wait_for_pid_gone(
        &mut ccid,
        command_pid,
        "the job command after the forwarded SIGTERM",
    );
}

/// A job command that ignores `SIGTERM` is given the grace period and then killed with
/// `SIGKILL` to its pid, so it cannot hold the locks until the runner's own timeout.
#[test]
fn a_job_command_ignoring_sigterm_is_killed_after_the_grace() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let pidfile = root.join("cmd.pid");
    let repo = supervised_job_repo(
        &root,
        &format!(
            "trap '' TERM; echo $$ > {}; while true; do sleep 1; done",
            pidfile.display()
        ),
    );
    let mut ccid = spawn_supervised_job(&repo);
    let command_pid = wait_for_pid_file(&mut ccid, &pidfile, None);
    let started = std::time::Instant::now();
    supervised_kill("-TERM", &ccid.id().to_string());
    let status = wait_supervised_child(
        &mut ccid,
        Some(command_pid),
        "the supervisor to kill the SIGTERM-ignoring command after the grace",
    );
    assert_eq!(
        status.code(),
        Some(137),
        "the supervisor exits with 128 + SIGKILL after the grace kill: {status:?} after {:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_secs(9),
        "the command gets its grace before the kill: {:?}",
        started.elapsed()
    );
    wait_for_pid_gone(
        &mut ccid,
        command_pid,
        "the job command after the SIGKILL past the grace",
    );
}
