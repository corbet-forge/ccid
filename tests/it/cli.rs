#![forbid(unsafe_code)]

use crate::Command;
use std::{
    fs,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[test]
fn cached_is_optional_and_never_hides_product_failures() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let binary = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ccid"));
    // Invoke by absolute path like current execute-job adapters, without
    // manually putting the tested runtime on PATH.
    let path = std::env::var_os("PATH").unwrap();
    // Exercise a default-pure check without storage, an explicit opt-out with
    // storage, and a failing check. None requires moon or fabricates a cache hit.
    for (storage, volatile, success) in [
        (false, false, true),
        (true, true, true),
        (false, false, false),
    ] {
        let contract = if volatile { "cache_pure=false\n" } else { "" };
        let action = if success {
            "commands=[['git','config','--file','marker','check.ran','yes']]"
        } else {
            "commands=[['false']]"
        };
        fs::write(root.join("ccid.toml"), format!("schema=1\nproject='fallback'\n[checks.test]\nkind='commands'\n{contract}{action}\n")).unwrap();
        let mut cmd = Command::new(&binary);
        cmd.args(["cached", "--repo"])
            .arg(root)
            .args(["--manifest", "ccid.toml", "--check", "test"])
            .env("PATH", &path)
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/checks/fallback",
            )
            .env("CI_CACHE_ROOT", root.join("targets"))
            .env("CARGO_TARGET_DIR", root.join("targets"))
            .env("CI_TIMEOUT", "30")
            .env_remove("CCID_RESULT_CACHE")
            .env_remove("CCID_CACHE_CHILD")
            .env_remove("CCID_CACHE_REPLAY_ONLY");
        if storage {
            cmd.env("CCID_RESULT_CACHE", root);
        }
        let output = cmd.output().unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("cache-bypass"));
        if success {
            assert!(fs::read_to_string(root.join(".ccid/results/test.jsonl"))
                .unwrap()
                .contains("check-success"));
            assert!(fs::read_to_string(root.join("marker"))
                .unwrap()
                .contains("ran = yes"));
            let metrics: serde_json::Value =
                serde_json::from_slice(&fs::read(root.join(".ccid/cache-metrics.json")).unwrap())
                    .unwrap();
            assert_eq!(metrics["result"]["requests"], 0);
            assert_eq!(metrics["bypassed"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn source_revision_is_embedded_without_a_repository() {
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .arg("source-revision")
        .current_dir(TempDir::new().unwrap().path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        ccid::SOURCE_REVISION
    );
}

#[test]
fn capabilities_name_the_runtime_modes_one_per_line() {
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .arg("capabilities")
        .current_dir(TempDir::new().unwrap().path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let names: Vec<&str> = stdout.lines().collect();
    let mut expected: Vec<&str> = ccid::runtime::CAPABILITIES.to_vec();
    expected.push(ccid::render::STAMP_CAPABILITY);
    #[cfg(unix)]
    expected.push(ccid::job_run::LOCAL_SIBLING_CREDENTIAL_CAPABILITY);
    assert_eq!(names, expected);
    // a fleet re-render refuses a channel ccid that does not print this line (it could render a repository down).
    assert!(names.contains(&"render-stamp"), "{stdout}");
    // runner-suite withholds the forge credential from a sibling-staging job when the ccid lacks this line.
    #[cfg(unix)]
    assert!(
        names.contains(&"local-sibling-credential-helper"),
        "{stdout}"
    );
    #[cfg(not(unix))]
    assert!(
        !names.contains(&"local-sibling-credential-helper"),
        "{stdout}"
    );
    // cidr's provisioned spool refuses a ccid that does not print this line.
    #[cfg(unix)]
    assert!(names.contains(&"runtime-provisioned"), "{stdout}");
}

#[test]
fn invalid_later_checks_fail_before_planning_or_executing_the_selection() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let target = root.join("unused-target");
    for invalid in [
        "kind='unknown'",
        "kind='cargo'\nactions=[]",
        "kind='cargo'\nactions=['misspelled']",
        "kind='cargo'\ntest_runner='misspelled'",
        "kind='cargo'\ntoolchain=''",
        "kind='javascript'\nmanager='misspelled'",
        "kind='javascript'\nscripts=['']",
        "kind='nix'\nmode='misspelled'",
        "kind='nix'\nmode='named'\nchecks=[]",
        "kind='commands'\ncommands=[]",
        "kind='commands'\ncommands=[['']]",
    ] {
        fs::write(
            root.join("ccid.toml"),
            format!(
                "schema=1\nproject='preflight'\n[checks.first]\nkind='commands'\ncommands=[['sh','-c','printf reached > marker']]\n[checks.later]\n{invalid}\n"
            ),
        )
        .unwrap();
        for plan in [false, true] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
            command
                .env_remove("CCID_RESULT_CACHE")
                .env_remove("CCID_REMOTE_CACHE");
            command
                .args([
                    "check",
                    "--manifest",
                    "ccid.toml",
                    "--check",
                    "first,later",
                    "--repo",
                ])
                .arg(root)
                .env("CARGO_TARGET_DIR", &target);
            if plan {
                command.arg("--plan");
            }
            let result = command.output().unwrap();
            assert!(!result.status.success(), "accepted {invalid}, plan={plan}");
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("Invalid check later:"),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(
                !target.exists(),
                "preflight must not create or lock the target"
            );
            assert!(
                !root.join("marker").exists(),
                "earlier commands must not execute"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn command_arguments_preserve_intentional_empty_strings() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(
        root.join("ccid.toml"),
        "schema=1\nproject='empty-argument'\n[checks.args]\nkind='commands'\ncommands=[['sh','-c','test \"$#\" = 1 && test -z \"$1\"','fixture','']]\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .args([
            "check",
            "--manifest",
            "ccid.toml",
            "--check",
            "args",
            "--repo",
        ])
        .arg(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("TMPDIR", root)
        .env("CI_JOBS", "1")
        .env("CI_NIX_JOBS", "1")
        .env_remove("CI_MIN_AVAILABLE_MB")
        .env_remove("CI_MEMORY_MB")
        .env_remove("CI_MEMORY_PER_JOB_MB")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(unix)]
#[test]
fn check_preserves_explicit_package_and_target_roots_and_cleans_its_scratch() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let target = root.join("warm-target");
    let report = root.join("scratch-path");
    let script = "test \"$UV_CACHE_DIR\" = /shared/uv && test \"$BUN_INSTALL_CACHE_DIR\" = /shared/bun && test \"$npm_config_cache\" = /shared/npm && test \"$CARGO_TARGET_DIR\" = \"$1\" && printf '%s' \"$TMPDIR\" > \"$2\"";
    let args = vec![
        "sh",
        "-c",
        script,
        "fixture",
        target.to_str().unwrap(),
        report.to_str().unwrap(),
    ];
    fs::write(
        root.join("ccid.toml"),
        format!(
            "schema=1\nproject='fixture'\n[checks.env]\nkind='commands'\ncommands=[{}]\n",
            serde_json::to_string(&args).unwrap()
        ),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .args([
            "check",
            "--manifest",
            "ccid.toml",
            "--check",
            "env",
            "--repo",
        ])
        .arg(root)
        .env("CARGO_TARGET_DIR", &target)
        .env("CI_CACHE_ROOT", root.join("unused"))
        .env("UV_CACHE_DIR", "/shared/uv")
        .env("BUN_INSTALL_CACHE_DIR", "/shared/bun")
        .env("npm_config_cache", "/shared/npm")
        .env("TMPDIR", root)
        .env("CI_JOBS", "1")
        .env("CI_NIX_JOBS", "1")
        .env_remove("CI_MIN_AVAILABLE_MB")
        .env_remove("CI_MEMORY_MB")
        .env_remove("CI_MEMORY_PER_JOB_MB")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(target.join(".ccid/lock").is_file());
    assert!(!root.join("unused").exists());
    let scratch = fs::read_to_string(report).unwrap();
    assert!(!std::path::Path::new(&scratch).exists());
    assert!(root.exists(), "the caller's scratch parent is retained");
}

/// Run one `commands` check that records the `TMPDIR` it was given. `inherited`
/// leaves the caller's `TMPDIR` (a real worker's nested one inside Crow); a path
/// replaces it.
#[cfg(unix)]
fn recorded_check_tmpdir(inherited: Option<&std::path::Path>) -> String {
    recorded_check_run(inherited, None).0
}

/// The recorded `TMPDIR` and the run's standard output. `platform_root` is
/// handed to ccid as `CCID_SCRATCH_ROOT`; the host's own value and
/// `XDG_RUNTIME_DIR` never leak into the run.
#[cfg(unix)]
fn recorded_check_run(
    inherited: Option<&std::path::Path>,
    platform_root: Option<&std::path::Path>,
) -> (String, String) {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let report = root.join("tmpdir");
    let args = vec![
        "sh",
        "-c",
        "printf '%s' \"$TMPDIR\" > \"$1\"",
        "fixture",
        report.to_str().unwrap(),
    ];
    fs::write(
        root.join("ccid.toml"),
        format!(
            "schema=1\nproject='socket'\n[checks.tmp]\nkind='commands'\ncommands=[{}]\n",
            serde_json::to_string(&args).unwrap()
        ),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .env_remove("CCID_SCRATCH_ROOT")
        .env_remove("XDG_RUNTIME_DIR")
        .args([
            "check",
            "--manifest",
            "ccid.toml",
            "--check",
            "tmp",
            "--repo",
        ])
        .arg(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("CI_JOBS", "1")
        .env("CI_NIX_JOBS", "1")
        .env_remove("CI_MIN_AVAILABLE_MB")
        .env_remove("CI_MEMORY_MB")
        .env_remove("CI_MEMORY_PER_JOB_MB");
    if let Some(tmpdir) = inherited {
        command.env("TMPDIR", tmpdir);
    }
    if let Some(platform_root) = platform_root {
        command.env("CCID_SCRATCH_ROOT", platform_root);
    }
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    (
        fs::read_to_string(report).unwrap(),
        String::from_utf8(result.stdout).unwrap(),
    )
}

/// `sockaddr_un.sun_path` holds 107 bytes of path; a checked program needs room
/// below `TMPDIR` for its own socket paths (64 bytes).
#[cfg(unix)]
fn assert_socket_room(tmpdir: &str) {
    assert!(
        tmpdir.len() + 64 <= 107,
        "TMPDIR {tmpdir} ({} bytes) leaves no room for a 64-byte socket path suffix",
        tmpdir.len()
    );
}

#[cfg(unix)]
#[test]
fn check_scratch_under_a_nested_tmpdir_leaves_room_for_unix_socket_paths() {
    let outer = tempfile::Builder::new()
        .prefix("t")
        .tempdir_in("/tmp")
        .unwrap();
    let nested = outer
        .path()
        .join("ccid-job-qtHmRu/nix-shell-258690-3654363251/ccid-job-p1d4KH");
    fs::create_dir_all(&nested).unwrap();
    let tmpdir = recorded_check_tmpdir(Some(&nested));
    assert_socket_room(&tmpdir);
    assert!(
        !std::path::Path::new(&tmpdir).starts_with(&nested),
        "the scratch root must not nest below the inherited TMPDIR: {tmpdir}"
    );
}

#[cfg(unix)]
#[test]
fn check_scratch_under_the_real_worker_tmpdir_leaves_room_for_unix_socket_paths() {
    assert_socket_room(&recorded_check_tmpdir(None));
}

/// A platform root below a world-writable directory (`/tmp` is one everywhere)
/// fails the hygiene rules: the run still succeeds, uses another scratch and
/// logs the rejection with its reason.
#[cfg(unix)]
#[test]
fn check_rejects_a_platform_scratch_root_below_a_world_writable_directory_and_still_runs() {
    use std::os::unix::fs::DirBuilderExt;
    let outer = tempfile::Builder::new()
        .prefix("t")
        .tempdir_in("/tmp")
        .unwrap();
    let platform = outer.path().join("platform-root");
    fs::DirBuilder::new().mode(0o700).create(&platform).unwrap();
    let (tmpdir, stdout) = recorded_check_run(None, Some(&platform));
    assert!(
        !std::path::Path::new(&tmpdir).starts_with(&platform),
        "a root below a world-writable ancestor must not be used: {tmpdir}"
    );
    assert_socket_room(&tmpdir);
    let event = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["event"] == "scratch-root")
        .unwrap_or_else(|| panic!("no scratch-root event in:\n{stdout}"));
    assert_eq!(event["path"].as_str(), Some(tmpdir.as_str()));
    let rejected = &event["rejected"][0];
    assert_eq!(rejected["source"], "CCID_SCRATCH_ROOT");
    assert!(
        rejected["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("writable by group or others")),
        "{rejected}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn sigterm_cancels_the_owned_command_and_releases_its_cache_lock() {
    cancellation_releases_owned_resources("-TERM");
}

#[cfg(target_os = "linux")]
#[test]
fn sigkill_of_enclosing_process_still_cleans_commands_scratch_and_cache_lock() {
    cancellation_releases_owned_resources("-KILL");
}

#[cfg(target_os = "linux")]
fn cancellation_releases_owned_resources(signal: &str) {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let pid_file = root.join("command.pid");
    let scratch_file = root.join("scratch.path");
    let cache = root.join("cache");
    let command = vec![
        "sh".to_owned(),
        "-c".into(),
        "trap '' TERM; echo $$ > \"$1\"; printf '%s' \"$TMPDIR\" > \"$2\"; while :; do sleep 10; done".into(),
        "fixture".into(),
        pid_file.to_string_lossy().into_owned(),
        scratch_file.to_string_lossy().into_owned(),
    ];
    fs::write(
        root.join("ccid.toml"),
        format!(
            "schema=1\nproject='signal-fixture'\n[checks.test]\nkind='commands'\ncommands=[{}]\n",
            serde_json::to_string(&command).unwrap()
        ),
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args([
            "check",
            "--manifest",
            "ccid.toml",
            "--check",
            "test",
            "--repo",
        ])
        .arg(root)
        .env("CARGO_TARGET_DIR", &cache)
        .env("CI_TIMEOUT", "30")
        .env("CI_JOBS", "1")
        .env("CI_NIX_JOBS", "1")
        // These tests assert the direct executor's own cleanup; an ambient
        // result cache would route the check through moon instead.
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .env_remove("CI_MEMORY_MB")
        .env_remove("CI_MEMORY_PER_JOB_MB")
        .env_remove("CI_MIN_AVAILABLE_MB")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut owned = FixtureCleanup {
        child,
        pid_file: pid_file.clone(),
    };
    let fixture_ready = || {
        fs::read_to_string(&pid_file)
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok())
            .is_some()
            && fs::read_to_string(&scratch_file)
                .ok()
                .is_some_and(|path| !path.is_empty() && std::path::Path::new(&path).exists())
    };
    // Wait for the event, not a clock: the fixture is ready, or ccid ended without starting it. The
    // child's own CI_TIMEOUT bounds the wait; a fixed few seconds failed under load (2026-12-19).
    while !fixture_ready() {
        if let Some(status) = owned.child.try_wait().unwrap() {
            panic!("ccid ended ({status}) before the fixture command and scratch were ready");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let command_pid = fs::read_to_string(&pid_file).unwrap();
    assert!(Command::new("kill")
        .args([signal, &owned.child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = owned.child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            panic!("ccid did not finish after {signal}");
        }
        thread::sleep(Duration::from_millis(20));
    };
    if signal == "-TERM" {
        assert_eq!(status.code(), Some(2));
    } else {
        assert!(!status.success());
    }
    let scratch = fs::read_to_string(scratch_file).unwrap();
    // After an uncatchable outer kill, the supervisor finishes asynchronously.
    while std::path::Path::new(&scratch).exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let path = format!("/proc/{}/stat", command_pid.trim());
    let stat = fs::read_to_string(path);
    assert!(
        stat.as_ref().is_err() || stat.unwrap().split_whitespace().nth(2) == Some("Z"),
        "owned command survived cancellation"
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(cache.join(".ccid/lock"))
        .unwrap();
    lock.try_lock()
        .expect("cache lock released after cancellation");
    assert!(
        !std::path::Path::new(&scratch).exists(),
        "owned scratch removed after cancellation"
    );
}

#[cfg(target_os = "linux")]
struct FixtureCleanup {
    child: std::process::Child,
    pid_file: std::path::PathBuf,
}
#[cfg(target_os = "linux")]
impl Drop for FixtureCleanup {
    fn drop(&mut self) {
        if let Ok(pid) = fs::read_to_string(&self.pid_file) {
            if let Ok(pid) = pid.trim().parse::<u32>() {
                // The fixture shell is the leader of the process group ccid owns.
                let _ = Command::new("kill")
                    .args(["-KILL", "--", &format!("-{pid}")])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A failing `ccid check` says which check failed, with its exit code: the direct runner's
/// bare "`false` failed: exit status: 1" named only the program, and the check name was lost.
#[test]
fn a_failing_direct_check_names_the_check_and_its_exit_code() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(
        root.join("ccid.toml"),
        "schema=1\nproject='fallback'\n[checks.mycheck]\nkind='commands'\ncommands=[['sh','-c','echo boom >&2; exit 3']]\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args([
            "check",
            "--repo",
            ".",
            "--manifest",
            "ccid.toml",
            "--check",
            "mycheck",
        ])
        .current_dir(root)
        .env("CI_TIMEOUT", "30")
        .env("CI_JOBS", "1")
        .env("CI_NIX_JOBS", "1")
        .env("CARGO_TARGET_DIR", root.join("targets"))
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .env_remove("CCID_PLACEMENT_FILE")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("check mycheck failed"),
        "the failing check is named: {stderr}"
    );
    assert!(
        stderr.contains("exit status: 3") || stderr.contains("exited with code 3"),
        "its exit code is named: {stderr}"
    );
}

/// What a fake moon does when cmnp probes it: `probe:t` computed once per identity, then restored from the shared outputs.
#[cfg(unix)]
const ANSWERS_PROBE: &str = r#"if [ "$2" = probe:t ]; then id=$(grep -o 'CCID_TOOL_IDENTITY": "[0-9a-f]*' moon.yml | grep -o '[0-9a-f]*$'); s=.moon/cache/outputs/$id
if [ -f $s/done ]; then status=cached; cp -R $s/tree/. .
else status=passed; sh check; mkdir -p $s/tree/.ccid/results; cp probe.out $s/tree/; cp .ccid/results/t.jsonl $s/tree/.ccid/results/; : > $s/done; fi
printf '{"context":{"targetStates":{"probe:t":{"hash":"%s"}}},"actions":[{"node":{"action":"run-task","params":{"target":"probe:t"}},"status":"%s"}]}' "$id" $status > .moon/cache/runReport.json
exit 0; fi
"#;

/// The executor's own result cache passes no runner marker on to a cargo check and keys none for it. What it is asked
/// for must still differ between a runner and elsewhere, or a runner replays what was made elsewhere.
#[test]
#[cfg(unix)]
fn the_result_cache_is_never_asked_for_the_same_work_on_a_runner_and_elsewhere() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(
        root.join("ccid.toml"),
        "schema=1\nproject='apart'\n[checks.mycheck]\nkind='commands'\ncommands=[['sh','-c','true']]\ncache_tools=[['sh','--version']]\n",
    )
    .unwrap();
    // A fake moon that keeps the tasks it was given.
    let bin = root.join("bin");
    crate::write_program(
        &bin.join("moon"),
        format!("#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"moon 2.5.3\"; exit 0; fi\n{ANSWERS_PROBE}cat moon.yml > asked\nexit 1\n"),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let store = TempDir::new().unwrap();
    let asked = |marker: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .args(["cached", "--repo", ".", "--manifest", "ccid.toml"])
            .args(["--check", "mycheck"])
            .current_dir(&root)
            .env("PATH", &path)
            .env("CI_REPOSITORY_URL", "https://example.invalid/checks/apart")
            .env("CI_CACHE_ROOT", root.join("targets"))
            .env("CARGO_TARGET_DIR", root.join("targets"))
            .env("CCID_RESULT_CACHE", store.path())
            .env("CI_TIMEOUT", "60")
            .env("CI_JOBS", "1")
            .env_remove("CCID_REMOTE_CACHE")
            .env_remove("CCID_PLACEMENT_FILE");
        for name in [
            "CI",
            "ACT",
            "GITHUB_ACTIONS",
            "FORGEJO_ACTIONS",
            "GITEA_ACTIONS",
        ] {
            command.env_remove(name);
        }
        if let Some(name) = marker {
            command.env(name, "true");
        }
        command.output().unwrap();
        let tasks = fs::read_to_string(root.join("asked")).expect("the executor asked moon");
        fs::remove_file(root.join("asked")).unwrap();
        tasks
            .split("CCID_TOOL_IDENTITY\": \"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("the identity of the task")
            .to_owned()
    };
    let elsewhere = asked(None);
    assert_eq!(asked(None), elsewhere);
    // The executor keys neither of these forge variables itself.
    assert_ne!(asked(Some("FORGEJO_ACTIONS")), elsewhere);
    assert_ne!(asked(Some("GITHUB_ACTIONS")), elsewhere);
}

/// Programs that stand in for a runner's: `nix`, whose flake check says when it runs and under what,
/// and whatever the test adds. Nothing of this machine's PATH but what the run needs, so no `cida` of
/// its own.
#[cfg(target_os = "linux")]
struct HeavyWorld {
    _temp: TempDir,
    base: std::path::PathBuf,
    root: std::path::PathBuf,
    bin: std::path::PathBuf,
    path: String,
}

#[cfg(target_os = "linux")]
impl HeavyWorld {
    /// `check` is what `nix flake check` runs.
    fn new(check: &str) -> Self {
        let temp = TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (root, bin, tools) = (base.join("repo"), base.join("bin"), base.join("tools"));
        for dir in [&root, &bin, &tools] {
            fs::create_dir_all(dir).unwrap();
        }
        for name in [
            "git", "sh", "cat", "flock", "mkdir", "rmdir", "sleep", "cp", "grep",
        ] {
            let found = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
                .unwrap();
            std::os::unix::fs::symlink(found, tools.join(name)).unwrap();
        }
        crate::write_program(
            &bin.join("nix"),
            format!(
                "#!/bin/sh\nB='{}'\ncase \"$*\" in\n*currentSystem*) printf x86_64-linux ;;\n*attrNames*) echo '[\"a\"]' ;;\n'flake check'*) {check} ;;\n*) echo 'nix 2.0' ;;\nesac\n",
                base.display()
            ),
        );
        fs::write(
            root.join("ccid.toml"),
            "schema=1\nproject='gate'\n[checks.flake]\nkind='nix'\nmode='native'\n",
        )
        .unwrap();
        fs::write(root.join("flake.nix"), "{ outputs = _: {}; }\n").unwrap();
        fs::write(
            root.join("flake.lock"),
            "{\"nodes\":{\"root\":{}},\"root\":\"root\",\"version\":7}\n",
        )
        .unwrap();
        fs::write(root.join(".gitignore"), ".ccid/\n.moon/\nmoon.yml\n").unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "one",
            ],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&root)
                .status()
                .unwrap()
                .success());
        }
        let path = format!("{}:{}", bin.display(), tools.display());
        Self {
            _temp: temp,
            base,
            root,
            bin,
            path,
        }
    }

    /// `ccid` on a runner slot whose lock is `lock`.
    fn ccid(&self, args: &[&str], lock: &std::path::Path) -> std::process::Command {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", &self.base)
            .env("CI", "true")
            .env("CCID_HEAVY_LOCK", lock)
            .env("CI_REPOSITORY_URL", "https://example.invalid/checks/gate")
            .env("CI_CACHE_ROOT", self.base.join("targets"))
            .env("CARGO_TARGET_DIR", self.base.join("targets"))
            .env("CI_TIMEOUT", "60")
            .env("CI_JOBS", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command
    }
}

#[cfg(target_os = "linux")]
const CHECK: [&str; 7] = [
    "check",
    "--repo",
    ".",
    "--manifest",
    "ccid.toml",
    "--check",
    "flake",
];

/// Says whether the slot's lock is held while the check runs, and that a nested `heavy-lock` is told.
#[cfg(target_os = "linux")]
const UNDER_LOCK: &str =
    "flock -n -E 75 \"$CCID_HEAVY_LOCK\" sh -c 'exit 0'; echo \"$? $HEAVY_LOCK_HELD\" >>\"$B/ran\"";

/// The lock and then the gate: a usable gate runs the check while the lock is held; a gate that does not
/// start the check leaves it under the lock alone and says so once. Below the result cache too, where
/// the task's environment is filtered.
#[test]
#[cfg(target_os = "linux")]
fn an_unusable_memory_gate_leaves_the_nix_check_under_the_heavy_lock() {
    let world = HeavyWorld::new(UNDER_LOCK);
    let (base, ran) = (&world.base, world.base.join("ran"));
    let (inner, code) = (base.join("inner"), base.join("code"));
    // A moon that runs the one task, with the environment the executor gave it.
    crate::write_program(
        &world.bin.join("moon"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'moon 2.5.3'; exit 0; fi\n{ANSWERS_PROBE}ccid check --repo . --manifest ccid.toml --check flake >'{}' 2>&1\necho $? >'{}'\n",
            inner.display(),
            code.display()
        ),
    );
    let cida = world.bin.join("cida");
    let usable =
        "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n".to_owned();
    for (fault, script, executable) in [
        ("usable", usable.clone(), true),
        ("cida absent", usable.clone(), false),
        ("cida refuses", "#!/bin/sh\nexit 3\n".to_owned(), true),
        ("cida fails", "#!/bin/sh\nexit 1\n".to_owned(), true),
    ] {
        for cached in [false, true] {
            let _ = fs::remove_file(&cida);
            crate::write_program(&cida, &script);
            if !executable {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&cida, fs::Permissions::from_mode(0o644)).unwrap();
            }
            // every case runs in a repository that no earlier case has left anything in
            for left in [".ccid", ".moon", "moon.yml"] {
                let left = world.root.join(left);
                let _ = fs::remove_dir_all(&left);
                let _ = fs::remove_file(&left);
            }
            for left in [&ran, &inner, &code] {
                let _ = fs::remove_file(left);
            }
            let _ = fs::remove_dir_all(base.join("targets"));
            let store = TempDir::new().unwrap();
            let lock = base.join("slot-a.lock");
            let (said, passed) = if cached {
                let outer = world
                    .ccid(
                        &[
                            "cached",
                            "--repo",
                            ".",
                            "--manifest",
                            "ccid.toml",
                            "--check",
                            "flake",
                        ],
                        &lock,
                    )
                    .env("CCID_RESULT_CACHE", store.path())
                    .output()
                    .unwrap();
                let said = fs::read_to_string(&inner).unwrap_or_else(|_| {
                    panic!(
                        "{fault}: the task did not run: {}{}",
                        String::from_utf8_lossy(&outer.stdout),
                        String::from_utf8_lossy(&outer.stderr)
                    )
                });
                (said, fs::read_to_string(&code).unwrap().trim() == "0")
            } else {
                let output = world.ccid(&CHECK, &lock).output().unwrap();
                let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
                said.push_str(&String::from_utf8_lossy(&output.stderr));
                (said, output.status.success())
            };
            assert!(passed, "{fault}, cached {cached}: {said}");
            assert_eq!(
                fs::read_to_string(&ran).unwrap(),
                "75 1\n",
                "{fault}, cached {cached}: {said}"
            );
            assert_eq!(
                said.matches("::warning title=memory gate::").count(),
                usize::from(fault != "usable"),
                "{fault}, cached {cached}: {said}"
            );
        }
    }
}

/// The lock's holder waits in `cida admit` for memory that another caller has booked, and that caller, inside
/// its admitted run, meets the held lock: it must go on without it, or neither ever ends.
#[test]
#[cfg(target_os = "linux")]
fn an_admitted_caller_does_not_wait_for_a_lock_whose_holder_waits_for_admission() {
    // inside an admitted run the holder would not wait for the lock either: nothing here would be tested
    if admitted_above() {
        eprintln!("skipped: this test run is inside an admitted run (CIDA_ADMIT_HELD)");
        return;
    }
    let world = HeavyWorld::new("echo ran >>\"$B/ran\"");
    // One seat: a run outside takes it or waits for it (saying so), a run inside passes: one that has the variable
    // or is below a process that has it (cida finds the seat of a parent when the environment was cleared).
    crate::write_program(
        &world.bin.join("cida"),
        format!(
            "#!/bin/sh\nB='{}'\nwhile [ \"$1\" != -- ]; do shift; done; shift\np=$$\nwhile [ \"$p\" -gt 1 ]; do\n  ! grep -qz '^CIDA_ADMIT_HELD=' /proc/$p/environ 2>/dev/null || exec \"$@\"\n  while read -r k v _; do [ \"$k\" != PPid: ] || break; done </proc/$p/status; p=$v\ndone\nn=0\nuntil mkdir \"$B/seat\" 2>/dev/null; do : >\"$B/waits\"; n=$((n+1)); [ $n -lt 2400 ] || exit 3; sleep 0.05; done\nCIDA_ADMIT_HELD=first \"$@\"; s=$?; rmdir \"$B/seat\"; exit $s\n",
            world.base.display()
        ),
    );
    let lock = world.base.join("slot-a.lock");
    let seat = world.base.join("seat");
    let limit = std::time::Duration::from_secs(40);
    // a slot has a target of its own, as on a runner
    let caller = |slot: &str| {
        let mut command = world.ccid(&CHECK, &lock);
        command
            .env("CI_CACHE_ROOT", world.base.join(slot))
            .env("CARGO_TARGET_DIR", world.base.join(slot));
        command
    };
    // Two processes above the second caller, as `cida admit run` and what clears an environment: the outer one
    // has the variable, the one between and the caller do not.
    let (outer, middle) = (world.base.join("outer.sh"), world.base.join("middle.sh"));
    fs::write(
        &outer,
        "m=$1; shift; (unset CIDA_ADMIT_HELD; exec sh \"$m\" \"$@\"); exit $?\n",
    )
    .unwrap();
    fs::write(&middle, "\"$@\"; exit $?\n").unwrap();
    let below = |ccid: std::process::Command| {
        let mut command = std::process::Command::new("sh");
        command
            .arg(&outer)
            .arg(&middle)
            .arg(ccid.get_program())
            .args(ccid.get_args())
            .current_dir(&world.root)
            .env_clear()
            .envs(ccid.get_envs().filter_map(|(k, v)| Some((k, v?))))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command
    };
    for cleared in [false, true] {
        for left in ["waits", "ran"] {
            let _ = fs::remove_file(world.base.join(left));
        }
        // the second caller's booking
        fs::create_dir(&seat).unwrap();
        let holder = caller("one").spawn().unwrap();
        let until = std::time::Instant::now() + limit;
        while !world.base.join("waits").exists() {
            assert!(
                std::time::Instant::now() < until,
                "the holder never asked for admission"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let (seats, _booking) = booking(&world, true);
        let mut second_caller = caller("two");
        second_caller.env("CIDA_ADMIT_SHARED_DIR", &seats);
        let mut admitted = if cleared {
            below(second_caller)
        } else {
            second_caller
        }
        .env("CIDA_ADMIT_HELD", SEAT)
        .spawn()
        .unwrap();
        let until = std::time::Instant::now() + limit;
        let ended = loop {
            if admitted.try_wait().unwrap().is_some() {
                break true;
            }
            if std::time::Instant::now() >= until {
                admitted.kill().unwrap();
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // the second run ends and frees its booking: the holder is admitted
        fs::remove_dir(&seat).unwrap();
        let second = admitted.wait_with_output().unwrap();
        let first = holder.wait_with_output().unwrap();
        assert!(
            ended,
            "cleared {cleared}: the admitted caller waits for the lock: {second:?}"
        );
        assert!(second.status.success(), "{second:?}");
        assert!(first.status.success(), "{first:?}");
        assert_eq!(
            String::from_utf8_lossy(&second.stderr)
                .matches("runs without the lock")
                .count(),
            1,
            "{second:?}"
        );
        assert_eq!(
            fs::read_to_string(world.base.join("ran")).unwrap(),
            "ran\nran\n"
        );
    }
}

/// Whether this test process or one above it was started with `CIDA_ADMIT_HELD`.
#[cfg(target_os = "linux")]
fn admitted_above() -> bool {
    let mut pid = std::process::id();
    while pid > 1 {
        let environ = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        if environ
            .split(|b| *b == 0)
            .any(|entry| entry.starts_with(b"CIDA_ADMIT_HELD="))
        {
            return true;
        }
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        pid = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok())
            .unwrap_or(0);
    }
    false
}

/// A step that holds the lock waits for the gate only for a part of its deadline: when `cida` gives up, the check
/// still runs under the lock alone, within the same `CI_TIMEOUT`.
#[test]
#[cfg(target_os = "linux")]
fn a_wait_for_admission_that_runs_out_leaves_time_for_the_check_under_the_lock() {
    let world = HeavyWorld::new(UNDER_LOCK);
    // a `cida` with no memory to give: it waits the time it is given, then refuses without starting anything
    crate::write_program(
        &world.bin.join("cida"),
        format!(
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do [ \"$1\" != --wait-timeout-s ] || t=$2; shift; done\necho \"$t\" >'{}'\nsleep \"$t\"; exit 3\n",
            world.base.join("asked").display()
        ),
    );
    let output = world
        .ccid(&CHECK, &world.base.join("slot-a.lock"))
        .env("CI_TIMEOUT", "20")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let asked: u64 = fs::read_to_string(world.base.join("asked"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!((1..=10).contains(&asked), "half of what is left: {asked}");
    assert_eq!(
        fs::read_to_string(world.base.join("ran")).unwrap(),
        "75 1\n"
    );
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        said.contains("seconds for memory and was not admitted"),
        "{said}"
    );
}

/// The id of a booking, as `cida` writes it into `CIDA_ADMIT_HELD`.
#[cfg(target_os = "linux")]
const SEAT: &str = "0123456789abcdef0123456789abcdef";

/// A seat directory with the seat file of [`SEAT`], locked as its living holder keeps it or left behind.
#[cfg(target_os = "linux")]
fn booking(world: &HeavyWorld, living: bool) -> (std::path::PathBuf, fs::File) {
    let seats = world.base.join("seats");
    fs::create_dir_all(&seats).unwrap();
    let file = fs::File::create(seats.join(format!("{SEAT}.seat"))).unwrap();
    if living {
        file.lock().unwrap();
    }
    (seats, file)
}

/// The lock file held by a process that is not above the callers (a lock held above passes them), until released.
#[cfg(target_os = "linux")]
struct Elsewhere(std::process::Child);

#[cfg(target_os = "linux")]
impl Elsewhere {
    fn release(mut self) {
        drop(self.0.stdin.take());
        assert!(self.0.wait().unwrap().success());
    }
}

#[cfg(target_os = "linux")]
impl Drop for Elsewhere {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn held_elsewhere(lock: &std::path::Path) -> Elsewhere {
    let child = std::process::Command::new("flock")
        .arg(lock)
        .arg("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let probe = fs::File::create(lock).unwrap();
    while probe.try_lock().is_ok() {
        probe.unlock().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Elsewhere(child)
}

/// A caller that went past a busy lock holds nothing and says so to nobody: its children are not told of a lock,
/// and where its gate refuses, there is neither a lock nor a booking to run under.
#[test]
#[cfg(target_os = "linux")]
fn a_caller_that_went_past_the_lock_claims_none() {
    for (gate, runs) in [
        (
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n",
            true,
        ),
        ("#!/bin/sh\nexit 3\n", false),
    ] {
        let world = HeavyWorld::new(UNDER_LOCK);
        crate::write_program(&world.bin.join("cida"), gate);
        let (seats, _booking) = booking(&world, true);
        let lock = world.base.join("slot-a.lock");
        let _held = held_elsewhere(&lock);
        let output = world
            .ccid(&CHECK, &lock)
            .env("CIDA_ADMIT_HELD", SEAT)
            .env("CIDA_ADMIT_SHARED_DIR", &seats)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), runs, "{output:?}");
        assert_eq!(
            fs::read_to_string(world.base.join("ran")).unwrap_or_default(),
            if runs { "75 \n" } else { "" },
            "{output:?}"
        );
    }
}

/// A variable left over from a run that has ended (a shell or a server started inside it) does not let a caller
/// past the lock: it waits as every other caller does.
#[test]
#[cfg(target_os = "linux")]
fn a_left_over_booking_waits_for_the_lock() {
    use std::io::BufRead;
    for seat_file in [true, false] {
        let world = HeavyWorld::new(UNDER_LOCK);
        let (seats, _left) = booking(&world, false);
        if !seat_file {
            fs::remove_file(seats.join(format!("{SEAT}.seat"))).unwrap();
        }
        let lock = world.base.join("slot-a.lock");
        let held = held_elsewhere(&lock);
        let mut child = world
            .ccid(&CHECK, &lock)
            .env("CIDA_ADMIT_HELD", SEAT)
            .env("CIDA_ADMIT_SHARED_DIR", &seats)
            .spawn()
            .unwrap();
        let mut said = std::io::BufReader::new(child.stderr.take().unwrap()).lines();
        let first = said
            .by_ref()
            .map(Result::unwrap)
            .find(|line| line.contains("heavy-eval lock"))
            .unwrap_or_default();
        held.release();
        let rest: Vec<String> = said.map(Result::unwrap).collect();
        assert!(child.wait().unwrap().success(), "{first} {rest:?}");
        assert!(
            first.contains("waiting for the heavy-eval lock"),
            "seat file {seat_file}: {first}"
        );
    }
}

/// Without a gate, two slot files let two checks run at once and no more: the third waits. A `ccid` of
/// before the gate takes the same file the same way, which the lock held here stands for.
#[test]
#[cfg(target_os = "linux")]
fn two_slot_locks_still_admit_two_checks_and_the_third_waits() {
    // inside an admitted run no caller waits for a lock, whatever environment the test gives it
    if admitted_above() {
        eprintln!("skipped: this test run is inside an admitted run (CIDA_ADMIT_HELD)");
        return;
    }
    let world = HeavyWorld::new(
        "mkdir \"$CCID_HEAVY_LOCK.busy\" || echo overlap >>\"$B/bad\"; echo \"$CCID_HEAVY_LOCK\" >>\"$B/ran\"; sleep 1; rmdir \"$CCID_HEAVY_LOCK.busy\"",
    );
    crate::write_program(&world.bin.join("cida"), "#!/bin/sh\nexit 3\n");
    let (a, b) = (
        world.base.join("slot-a.lock"),
        world.base.join("slot-b.lock"),
    );
    // the older ccid on slot a: a process of its own, not above the callers (a lock held above passes them)
    let mut older = std::process::Command::new("flock")
        .arg(&a)
        .arg("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let probe = fs::File::create(&a).unwrap();
    while probe.try_lock().is_ok() {
        probe.unlock().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // a slot has a target of its own, as on a runner
    let caller = |slot: &str, lock: &std::path::Path| {
        let mut command = world.ccid(&CHECK, lock);
        command
            .env("CI_CACHE_ROOT", world.base.join(slot))
            .env("CARGO_TARGET_DIR", world.base.join(slot));
        command
    };
    let mut first = caller("one", &a).spawn().unwrap();
    let second = caller("two", &a).spawn().unwrap();
    let other = caller("three", &b).output().unwrap();
    assert!(other.status.success(), "{other:?}");
    let ran = fs::read_to_string(world.base.join("ran")).unwrap();
    assert_eq!(ran, format!("{}\n", b.display()), "slot a is held");
    assert!(first.try_wait().unwrap().is_none(), "it waits for slot a");
    drop(older.stdin.take());
    assert!(older.wait().unwrap().success());
    assert!(first.wait().unwrap().success());
    assert!(second.wait_with_output().unwrap().status.success());
    let ran = fs::read_to_string(world.base.join("ran")).unwrap();
    assert_eq!(ran.lines().count(), 3);
    assert!(!world.base.join("bad").exists(), "two ran on one slot file");
}

/// A killed `ccid` leaves no lock behind, although what it started still runs.
#[test]
#[cfg(target_os = "linux")]
fn a_killed_ccid_frees_its_heavy_lock() {
    let world = HeavyWorld::new("echo >\"$B/ran\"; sleep 20");
    let lock = world.base.join("slot-a.lock");
    let mut child = world.ccid(&CHECK, &lock).spawn().unwrap();
    let ran = world.base.join("ran");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !ran.exists() {
        assert!(std::time::Instant::now() < until, "the check never started");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let file = fs::File::open(&lock).unwrap();
    assert!(file.try_lock().is_err(), "held while the check runs");
    child.kill().unwrap();
    child.wait().unwrap();
    // the kernel may still be taking the process apart; the check it started runs much longer
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while file.try_lock().is_err() {
        assert!(std::time::Instant::now() < until, "held after ccid is gone");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Below a caller that holds the lock already, none is taken again.
#[test]
#[cfg(target_os = "linux")]
fn a_nix_check_below_a_held_lock_does_not_wait_for_it() {
    let world = HeavyWorld::new("echo \"held $HEAVY_LOCK_HELD\" >>\"$B/ran\"");
    crate::write_program(&world.bin.join("cida"), "#!/bin/sh\nexit 3\n");
    let lock = world.base.join("slot-a.lock");
    let above = fs::File::create(&lock).unwrap();
    above.lock().unwrap();
    let output = world
        .ccid(&CHECK, &lock)
        .env("HEAVY_LOCK_HELD", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(world.base.join("ran")).unwrap(),
        "held 1\n"
    );
}

/// What each of `clones` fresh checkouts of one commit printed and told its `CCID_SKIPS` file, over one store and one
/// executor cache, for a check that appends to a list of runs and then does `after` (`$runs` names the list).
#[cfg(unix)]
fn fresh_checkouts(clones: usize, after: &str) -> (Vec<(String, String)>, usize) {
    fresh_checkouts_with(clones, after, ANSWERS_PROBE)
}

/// [`fresh_checkouts`] with a moon that answers cmnp's probe as `probe` says. It reports a version that is newer than
/// any released one: the version decides nothing.
#[cfg(unix)]
fn fresh_checkouts_with(clones: usize, after: &str, probe: &str) -> (Vec<(String, String)>, usize) {
    let temp = TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (origin, stash, runs) = (base.join("origin"), base.join("stash"), base.join("runs"));
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&stash).unwrap();
    fs::write(origin.join(".gitignore"), ".ccid/\n.moon/\nmoon.yml\n").unwrap();
    fs::write(
        origin.join("ccid.toml"),
        format!(
            "schema=1\nproject='replay'\n[checks.mycheck]\nkind='commands'\ncommands=[['sh','-c','runs={}; echo ran >> $runs; {after}']]\ncache_tools=[['sh','--version']]\n",
            runs.display()
        ),
    )
    .unwrap();
    // A fake moon: it runs a task once per identity, keeps the receipt, and restores it as a replay the next time.
    let bin = base.join("bin");
    crate::write_program(
        &bin.join("moon"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'moon 99.0.0'; exit 0; fi\n{probe}target=$2 check=${{2#*:}}\nmkdir -p .moon/cache .ccid/results\nkept=$check-$(grep -o 'CCID_TOOL_IDENTITY\": \"[0-9a-f]*' moon.yml | grep -o '[0-9a-f]*$')\nif [ -f '{stash}'/\"$kept\" ]; then status=cached; cp '{stash}'/\"$kept\" .ccid/results/\"$check\".jsonl\nelse status=passed; CCID_RECEIPT=\"$PWD/.ccid/results/$check.jsonl\" ccid check --repo . --manifest ccid.toml --check \"$check\" || exit 1; cp .ccid/results/\"$check\".jsonl '{stash}'/\"$kept\"; fi\nprintf '{{\"context\":{{\"targetStates\":{{\"%s\":{{\"state\":\"passed\",\"hash\":\"%064d\"}}}}}},\"actions\":[{{\"node\":{{\"action\":\"run-task\",\"params\":{{\"target\":\"%s\"}}}},\"status\":\"%s\"}}]}}' \"$target\" 0 \"$target\" \"$status\" > .moon/cache/runReport.json\n",
            stash = stash.display()
        ),
    );
    let git = |directory: &std::path::Path, arguments: &[&str]| {
        assert!(Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main"
            ])
            .args(arguments)
            .current_dir(directory)
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&origin, &["init", "-q"]);
    git(&origin, &["add", "."]);
    git(&origin, &["commit", "-qm", "one"]);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let store = TempDir::new().unwrap();
    let answers = (0..clones)
        .map(|number| {
            let clone = format!("clone-{number}");
            git(&base, &["clone", "-q", "origin", &clone]);
            let root = base.join(&clone);
            let told = base.join(format!("told-{number}"));
            let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
            command
                .args(["cached", "--repo", ".", "--manifest", "ccid.toml"])
                .args(["--check", "mycheck"])
                .current_dir(&root)
                .env("PATH", &path)
                .env("CI_REPOSITORY_URL", "https://example.invalid/checks/replay")
                .env("CI_CACHE_ROOT", base.join("targets"))
                .env("CARGO_TARGET_DIR", base.join("targets"))
                .env("CCID_RESULT_CACHE", store.path())
                .env("CI_TIMEOUT", "60")
                .env("CI_JOBS", "1")
                .env("CCID_SKIPS", &told)
                // Not the directory of the job that runs these tests.
                .env("RUNNER_TEMP", &base)
                // The revision of the job that runs these tests is no commit of the checkout under test.
                .env_remove("CI_COMMIT_SHA")
                .env_remove("CCID_REMOTE_CACHE")
                .env_remove("CCID_PLACEMENT_FILE");
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{clone}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            (
                String::from_utf8_lossy(&output.stdout).into_owned(),
                fs::read_to_string(told).unwrap_or_default(),
            )
        })
        .collect();
    let ran = fs::read_to_string(runs).unwrap().lines().count();
    (answers, ran)
}

/// Two fresh checkouts of one commit and one store: the second is answered by the executor's replay, and the restored
/// receipt says a test was skipped, so the check runs. No checkout holds a receipt before its run.
#[test]
#[cfg(unix)]
fn a_replayed_run_that_skipped_runs_again_in_a_fresh_checkout() {
    let (answers, ran) = fresh_checkouts(2, "echo \"SKIPPED: no key\"");
    for (number, (said, told)) in answers.iter().enumerate() {
        assert_eq!(said.contains("replay-refused"), number == 1, "{number}");
        // The caller's file hears of the skip either way: from the run, and from the run made again.
        assert!(told.contains("SKIPPED: no key"), "{number}: {told}");
    }
    assert_eq!(ran, 2);
}

/// A moon that fails the probe costs the reuse of moon tasks only: the check runs plain, in the environment of its
/// moon task, and its pass answers the next checkout.
#[test]
#[cfg(unix)]
fn without_a_usable_moon_a_pass_is_still_kept() {
    let (answers, ran) = fresh_checkouts_with(2, "true", "[ \"$2\" = probe:t ] && exit 1\n");
    let said = &answers[0].0;
    assert!(said.contains("moon probe failed for moon 99.0.0"), "{said}");
    assert!(said.contains("\"declared_environment\":true"), "{said}");
    assert!(said.contains("verdict-record"), "{said}");
    assert!(
        answers[1].0.contains("\"verdict\":\"hit\""),
        "{}",
        answers[1].0
    );
    assert_eq!(ran, 1);
}

/// One run that skipped does not keep a check from ever being kept again: the run made again is clean, is stored, and
/// the next checkout is answered by the store.
#[test]
#[cfg(unix)]
fn a_clean_run_after_a_skipped_one_is_kept() {
    let (answers, ran) =
        fresh_checkouts(3, "[ $(wc -l < $runs) -gt 1 ] || echo \"SKIPPED: no key\"");
    assert!(answers[1].0.contains("replay-refused"), "{}", answers[1].0);
    assert!(answers[1].0.contains("verdict-record"), "{}", answers[1].0);
    let (said, told) = &answers[2];
    assert!(said.contains("\"verdict\":\"hit\""), "{said}");
    // A stored pass is one in which nothing was skipped: its caller is told nothing.
    assert_eq!(told, "");
    assert_eq!(ran, 2);
}

/// A failing `ccid cached` run through moon says `moon failed for checks <name>` with the
/// exit code. Before, only the runner's bare "`moon` failed: exit status: 1" reached stderr.
#[test]
#[cfg(unix)]
fn a_failing_cached_check_names_moon_the_check_and_its_exit_code() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(
        root.join("ccid.toml"),
        "schema=1\nproject='fallback'\n[checks.mycheck]\nkind='commands'\ncommands=[['sh','-c','exit 4']]\ncache_inputs=['ccid.toml']\n",
    )
    .unwrap();
    // A fake moon: `--version` answers a supported version so the cache path is taken, and
    // `run` fails the way a real failing task run does.
    let bin = root.join("bin");
    crate::write_program(
        &bin.join("moon"),
        format!("#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"moon 2.5.3\"; exit 0; fi\n{ANSWERS_PROBE}exit 1\n"),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args([
            "cached",
            "--repo",
            ".",
            "--manifest",
            "ccid.toml",
            "--check",
            "mycheck",
        ])
        .current_dir(&root)
        .env("PATH", &path)
        .env(
            "CI_REPOSITORY_URL",
            "https://example.invalid/checks/fallback",
        )
        .env("CI_CACHE_ROOT", root.join("targets"))
        .env("CARGO_TARGET_DIR", root.join("targets"))
        .env("CI_TIMEOUT", "60")
        .env("CI_JOBS", "1")
        .env_remove("CCID_REMOTE_CACHE")
        .env_remove("CCID_PLACEMENT_FILE")
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mycheck"),
        "the failing check is named: {stderr}"
    );
    assert!(
        stderr.contains("moon") && stderr.contains("exit status")
            || stderr.contains("exited with code"),
        "moon and the exit code are named: {stderr}"
    );
}
