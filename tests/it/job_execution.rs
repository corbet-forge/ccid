#![cfg(unix)]
use crate::Command;
use serde_json::json;
use std::{fs, path::Path};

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
}
