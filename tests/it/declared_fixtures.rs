//! Declared native fixtures: `setup` before the check, variables in its commands,
//! `teardown` after, also when the check fails (docs/fixtures.md).
#![forbid(unsafe_code)]

use crate::Command;
use std::{fs, path::Path};
use tempfile::TempDir;

fn run(root: &Path, manifest: &str) -> std::process::Output {
    run_checks(root, manifest, &["test"])
}

fn run_checks(root: &Path, manifest: &str, checks: &[&str]) -> std::process::Output {
    fs::write(root.join("ccid.toml"), manifest).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["check", "--repo"])
        .arg(root)
        .args(["--manifest", "ccid.toml"])
        .args(checks.iter().flat_map(|check| ["--check", check]))
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env(
            "CI_REPOSITORY_URL",
            "https://example.invalid/checks/fixtures",
        )
        .env("CI_CACHE_ROOT", root.join("targets"))
        .env("CARGO_TARGET_DIR", root.join("targets"))
        .env("CI_TIMEOUT", "30")
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_CACHE_CHILD")
        .env_remove("CCID_CACHE_REPLAY_ONLY")
        .output()
        .unwrap()
}

fn manifest(setup: &str, check: &str) -> String {
    format!(
        "schema=1\nproject='fixtures'\n\
         [fixtures.native]\nsetup=['sh','-c','{setup}']\nteardown=['sh','-c','echo down > \"$PWD/torn-down\"; test -n \"$FIX_B\"']\nenv=['FIX_A','FIX_B']\n\
         [checks.test]\nkind='commands'\nfixtures=['native']\ncommands=[['sh','-c','{check}']]\n"
    )
}

const SETUP: &str = r#"printf "FIX_A=%s\nFIX_B=two\n" "$CCID_FIXTURE_DIR" > "$CCID_FIXTURE_ENV"; echo "$CCID_FIXTURE_DIR" > "$PWD/fixture-dir""#;

#[test]
fn the_check_sees_the_exported_variables_and_the_fixture_is_removed_after() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let output = run(
        root,
        &manifest(
            SETUP,
            r#"test "$FIX_B" = two && test -d "$FIX_A" && echo seen > "$PWD/seen""#,
        ),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("seen").exists());
    assert!(root.join("torn-down").exists());
    let dir = fs::read_to_string(root.join("fixture-dir")).unwrap();
    assert!(
        !Path::new(dir.trim()).exists(),
        "the private directory is removed"
    );
}

#[test]
fn a_failing_check_still_tears_the_fixture_down() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let output = run(root, &manifest(SETUP, "exit 3"));
    assert!(!output.status.success());
    assert!(root.join("torn-down").exists());
}

#[test]
fn a_check_ended_by_its_time_limit_still_tears_the_fixture_down() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("ccid.toml"), manifest(SETUP, "exec sleep 60")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["check", "--repo"])
        .arg(root)
        .args(["--manifest", "ccid.toml", "--check", "test"])
        .env(
            "CI_REPOSITORY_URL",
            "https://example.invalid/checks/fixtures",
        )
        .env("CI_CACHE_ROOT", root.join("targets"))
        .env("CARGO_TARGET_DIR", root.join("targets"))
        .env("CI_TIMEOUT", "5")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        root.join("torn-down").exists(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_setup_that_exports_something_undeclared_or_misses_a_name_stops_the_check() {
    for setup in [
        r#"printf "FIX_A=x\nFIX_B=y\nEXTRA=z\n" > "$CCID_FIXTURE_ENV""#,
        r#"printf "FIX_A=x\n" > "$CCID_FIXTURE_ENV""#,
        r#"printf "FIX_A=x\nFIX_B=\n" > "$CCID_FIXTURE_ENV""#,
    ] {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let output = run(root, &manifest(setup, r#"echo ran > "$PWD/seen""#));
        assert!(!output.status.success(), "{setup}");
        assert!(
            !root.join("seen").exists(),
            "the check must not run: {setup}"
        );
    }
}

#[test]
fn the_variables_do_not_leak_outside_the_check() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    // Both checks in one run, the one without the fixture after the one with it.
    let output = run_checks(
        root,
        &(manifest(SETUP, "true")
            + "[checks.other]\nkind='commands'\ncommands=[['sh','-c','test -z \"${FIX_B:-}\" && echo ran > \"$PWD/other\"']]\n"),
        &["test", "other"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("other").exists(), "the other check ran");
}

#[test]
fn a_check_naming_an_undeclared_fixture_or_a_reserved_variable_is_refused() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let output = run(
        root,
        "schema=1\nproject='fixtures'\n[checks.test]\nkind='commands'\nfixtures=['missing']\ncommands=[['true']]\n",
    );
    assert!(!output.status.success());
    let output = run(
        root,
        "schema=1\nproject='fixtures'\n[fixtures.bad]\nsetup=['true']\nenv=['PATH']\n[checks.test]\nkind='commands'\nfixtures=['bad']\ncommands=[['true']]\n",
    );
    assert!(!output.status.success());
}

/// `ccid fixture-run`: the same fixtures around one command, without a check.
#[cfg(unix)]
mod fixture_run {
    use crate::Command;
    use std::{
        fs,
        path::Path,
        process::{Child, Output, Stdio},
        thread,
        time::{Duration, Instant},
    };
    use tempfile::TempDir;

    /// A fixture that logs its start and stop to `log` and exports `FIX_<NAME>`.
    fn fixture(name: &str, before: &str) -> String {
        let upper = name.to_uppercase();
        format!(
            "[fixtures.{name}]\nsetup=['sh','-c','{before} echo up-{name} >> log; printf \"FIX_{upper}=%s\\n\" \"$CCID_FIXTURE_DIR\" > \"$CCID_FIXTURE_ENV\"']\nteardown=['sh','-c','echo down-{name} >> log; test -d \"$FIX_{upper}\"']\nenv=['FIX_{upper}']\n"
        )
    }

    fn repository(tables: &str) -> TempDir {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join(".ci")).unwrap();
        fs::write(
            temp.path().join(".ci/ccid.toml"),
            format!("schema=1\nproject='fixtures'\n[checks.test]\nkind='commands'\ncommands=[['false']]\n{tables}"),
        )
        .unwrap();
        temp
    }

    fn two() -> TempDir {
        repository(&(fixture("one", "") + &fixture("two", "")))
    }

    fn ccid(root: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command
            .arg("fixture-run")
            .args(args)
            .current_dir(root)
            .env("CI_TIMEOUT", "60");
        command
    }

    fn run(root: &Path, args: &[&str]) -> Output {
        ccid(root, args).output().unwrap()
    }

    fn log(root: &Path) -> Vec<String> {
        fs::read_to_string(root.join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn stderr(output: &Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    #[test]
    fn starts_in_the_given_order_stops_in_reverse_and_writes_nothing_else() {
        let temp = repository(
            &(fixture("one", "")
                + &fixture("two", r#"test -d "$FIX_ONE" && echo saw-one >> log;"#)),
        );
        let root = temp.path();
        let output = run(
            root,
            &[
                "one",
                "two",
                "--",
                "sh",
                "-c",
                r#"test -d "$FIX_ONE" && test -d "$FIX_TWO" && echo command >> log && echo "$FIX_ONE""#,
            ],
        );
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            log(root),
            ["up-one", "saw-one", "up-two", "command", "down-two", "down-one"]
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "only the command: {stdout}");
        assert!(
            !Path::new(stdout.trim()).exists(),
            "private directory removed"
        );
        // No cache and no verdict: the repository holds only what the test's own commands wrote.
        let mut entries: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, [".ci", "log"]);
    }

    #[test]
    fn exits_with_the_commands_status_after_stopping() {
        for (script, status) in [("exit 7", 7), ("kill -TERM $$", 143)] {
            let temp = two();
            let output = run(temp.path(), &["one", "--", "sh", "-c", script]);
            assert_eq!(output.status.code(), Some(status), "{}", stderr(&output));
            assert_eq!(log(temp.path()), ["up-one", "down-one"]);
        }
        let temp = two();
        let output = run(temp.path(), &["one", "--", "no-such-program-here"]);
        assert_eq!(output.status.code(), Some(2));
        assert!(stderr(&output).contains("cannot start no-such-program-here"));
        assert_eq!(log(temp.path()), ["up-one", "down-one"]);
    }

    #[test]
    fn a_later_fixture_that_does_not_start_stops_the_earlier_ones() {
        let temp = repository(&(fixture("one", "") + &fixture("two", "exit 3;")));
        let output = run(temp.path(), &["one", "two", "--", "touch", "ran"]);
        assert_eq!(output.status.code(), Some(2));
        assert!(
            stderr(&output).contains("Fixture two setup failed"),
            "{}",
            stderr(&output)
        );
        assert!(!temp.path().join("ran").exists());
        assert_eq!(log(temp.path()), ["up-one", "down-one"]);
    }

    #[test]
    fn a_fixture_that_does_not_stop_is_an_error_and_the_others_still_stop() {
        let temp = repository(
            &(fixture("one", "")
                + "[fixtures.stuck]\nsetup=['sh','-c','echo FIX_STUCK=x > \"$CCID_FIXTURE_ENV\"']\nteardown=['false']\nenv=['FIX_STUCK']\n"),
        );
        let output = run(temp.path(), &["one", "stuck", "--", "true"]);
        assert_eq!(output.status.code(), Some(2));
        let text = stderr(&output);
        assert!(text.contains("Fixture stuck teardown failed"), "{text}");
        assert!(text.contains("the command exited with status 0"), "{text}");
        assert_eq!(log(temp.path()), ["up-one", "down-one"]);
    }

    #[test]
    fn an_unknown_or_repeated_name_or_no_command_is_refused_before_any_start() {
        for (args, message) in [
            (
                &["one", "missing", "--", "true"][..],
                "fixture-run uses undeclared fixture missing",
            ),
            (
                &["one", "one", "--", "true"][..],
                "fixture-run lists fixture one twice",
            ),
            (&["one"][..], "<COMMAND>"),
            (&["one", "--"][..], "<COMMAND>"),
            (&["--", "true"][..], "<NAME>"),
        ] {
            let temp = two();
            let output = run(temp.path(), args);
            assert_eq!(output.status.code(), Some(2), "{args:?}");
            assert!(
                stderr(&output).contains(message),
                "{args:?}: {}",
                stderr(&output)
            );
            assert!(log(temp.path()).is_empty(), "{args:?}");
        }
    }

    /// Wait until `file` exists while `child` runs.
    fn wait_for(file: &Path, child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !file.exists() {
            assert!(child.try_wait().unwrap().is_none(), "ccid ended early");
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("never made {}", file.display());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn signal(child: &Child, signal: &str) {
        assert!(Command::new("sh")
            .args(["-c", "kill \"$1\" \"$2\"", "sh", signal])
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success());
    }

    /// The exit status, which has to come well before the sleeps of the tests end.
    fn end(mut child: Child) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status.code();
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("ccid did not end");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait for `root/ready`, send `name` to ccid alone, and return how it ended.
    fn interrupt(root: &Path, mut child: Child, name: &str) -> Option<i32> {
        wait_for(&root.join("ready"), &mut child);
        signal(&child, name);
        end(child)
    }

    fn start(root: &Path, args: &[&str]) -> Child {
        ccid(root, args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn an_interrupt_during_the_command_stops_the_fixtures() {
        for (signal, status) in [("-INT", 130), ("-TERM", 143), ("-HUP", 129)] {
            let temp = two();
            let root = temp.path();
            let child = start(
                root,
                &["one", "two", "--", "sh", "-c", "touch ready; exec sleep 50"],
            );
            assert_eq!(interrupt(root, child, signal), Some(status), "{signal}");
            assert_eq!(log(root), ["up-one", "up-two", "down-two", "down-one"]);
        }
    }

    #[test]
    fn an_interrupt_during_a_later_setup_stops_the_earlier_fixtures() {
        let temp =
            repository(&(fixture("one", "") + &fixture("two", "touch ready; exec sleep 50;")));
        let root = temp.path();
        let child = start(root, &["one", "two", "--", "touch", "ran"]);
        assert_eq!(interrupt(root, child, "-TERM"), Some(143));
        assert!(!root.join("ran").exists());
        assert_eq!(log(root), ["up-one", "down-one"]);
    }

    /// Long enough after a signal that the next one is a second one.
    const AFTER_ONE_STOP: Duration = Duration::from_millis(1200);

    #[test]
    fn one_stop_that_arrives_twice_lets_the_teardown_finish() {
        let temp = repository(&slow_teardown(2));
        let root = temp.path();
        let mut child = start(root, &["slow", "--", "true"]);
        wait_for(&root.join("stopping"), &mut child);
        signal(&child, "-TERM");
        thread::sleep(Duration::from_millis(100));
        signal(&child, "-TERM");
        assert_eq!(end(child), Some(143));
        assert_eq!(log(root), ["stopped"]);
    }

    #[test]
    fn a_killed_ccid_still_stops_the_command_and_the_fixtures() {
        let temp = two();
        let root = temp.path();
        let mut command = ccid(
            root,
            &[
                "one",
                "--",
                "sh",
                "-c",
                "echo $$ > command; touch ready; exec sleep 50",
            ],
        );
        command.stdout(Stdio::null()).stderr(Stdio::null());
        // As a runner kills a step: the whole process group of ccid.
        std::os::unix::process::CommandExt::process_group(&mut *command, 0);
        let mut child = command.spawn().unwrap();
        wait_for(&root.join("ready"), &mut child);
        assert!(Command::new("sh")
            .args(["-c", "kill -KILL -\"$1\"", "sh"])
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success());
        child.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(25);
        while log(root) != ["up-one", "down-one"] {
            assert!(Instant::now() < deadline, "{:?}", log(root));
            thread::sleep(Duration::from_millis(20));
        }
        let command = fs::read_to_string(root.join("command")).unwrap();
        assert!(!Path::new(&format!("/proc/{}", command.trim())).exists());
    }

    /// A fixture whose teardown takes `seconds` and says when it starts and when it is done.
    fn slow_teardown(seconds: u32) -> String {
        format!(
            "[fixtures.slow]\nsetup=['sh','-c','echo FIX_SLOW=x > \"$CCID_FIXTURE_ENV\"']\nteardown=['sh','-c','touch stopping; sleep {seconds}; echo stopped >> log']\nenv=['FIX_SLOW']\n"
        )
    }

    #[test]
    fn a_second_signal_ends_the_teardown_at_once() {
        let temp = repository(&(fixture("one", "") + &slow_teardown(40)));
        let root = temp.path();
        let mut child = start(
            root,
            &[
                "one",
                "slow",
                "--",
                "sh",
                "-c",
                "touch ready; exec sleep 50",
            ],
        );
        wait_for(&root.join("ready"), &mut child);
        signal(&child, "-TERM");
        wait_for(&root.join("stopping"), &mut child);
        thread::sleep(AFTER_ONE_STOP);
        signal(&child, "-TERM");
        assert_eq!(end(child), Some(143));
        // The slow teardown was cut, the earlier fixture was still stopped.
        assert_eq!(log(root), ["up-one", "down-one"]);
    }

    #[test]
    fn a_first_signal_during_a_teardown_lets_it_finish() {
        let temp = repository(&slow_teardown(2));
        let root = temp.path();
        let mut child = start(root, &["slow", "--", "true"]);
        wait_for(&root.join("stopping"), &mut child);
        signal(&child, "-INT");
        assert_eq!(end(child), Some(130), "an interrupted run never passes");
        assert_eq!(log(root), ["stopped"]);
    }

    #[test]
    fn a_command_that_traps_the_signal_and_passes_is_still_interrupted() {
        let temp = two();
        let root = temp.path();
        let child = start(
            root,
            &[
                "one",
                "--",
                "sh",
                "-c",
                "trap 'exit 0' TERM; touch ready; sleep 50 & wait",
            ],
        );
        assert_eq!(interrupt(root, child, "-INT"), Some(130));
        assert_eq!(log(root), ["up-one", "down-one"]);
    }

    /// Writes `alive` when the process named in `grandchild` still runs.
    const LOOK: &str = "[fixtures.look]\nsetup=['sh','-c','echo FIX_LOOK=x > \"$CCID_FIXTURE_ENV\"']\nteardown=['sh','-c','if grep -q \"^State:[[:space:]]*[RSD]\" /proc/$(cat grandchild)/status 2>/dev/null; then echo alive >> log; else echo gone >> log; fi']\nenv=['FIX_LOOK']\n";

    #[test]
    fn the_whole_process_group_is_gone_before_the_teardown() {
        // A grandchild that ignores SIGTERM, under a command that does not.
        let script =
            "sh -c 'trap \"\" TERM; exec sleep 50' & echo $! > grandchild; touch ready; wait";
        let temp = repository(LOOK);
        let root = temp.path();
        let child = start(root, &["look", "--", "sh", "-c", script]);
        assert_eq!(interrupt(root, child, "-TERM"), Some(143));
        assert_eq!(log(root), ["gone"]);
        // As for a check, what a passing command leaves behind ends with it.
        let temp = repository(LOOK);
        let output = run(
            temp.path(),
            &[
                "look",
                "--",
                "sh",
                "-c",
                "sleep 50 >/dev/null 2>&1 & echo $! > grandchild",
            ],
        );
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(log(temp.path()), ["gone"]);
    }

    #[test]
    fn what_fixtures_print_goes_to_standard_error() {
        let temp = repository(
            "[fixtures.loud]\nsetup=['sh','-c','echo from-setup; echo FIX_LOUD=x > \"$CCID_FIXTURE_ENV\"']\nteardown=['echo','from-teardown']\nenv=['FIX_LOUD']\n",
        );
        let output = run(temp.path(), &["loud", "--", "echo", "from-command"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "from-command\n");
        let text = stderr(&output);
        assert!(
            text.contains("from-setup") && text.contains("from-teardown"),
            "{text}"
        );
    }

    /// `ccid check --check other`, a check that waits with the slow fixture of `seconds` started.
    fn waiting_check(seconds: u32) -> (TempDir, Child) {
        let temp = repository(&(slow_teardown(seconds)
            + "[checks.other]\nkind='commands'\nfixtures=['slow']\ncommands=[['sh','-c','touch ready; exec sleep 50']]\n"));
        let root = temp.path();
        let mut child = Command::new(env!("CARGO_BIN_EXE_ccid"))
            .args(["check", "--repo", ".", "--check", "other"])
            .current_dir(root)
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/checks/fixtures",
            )
            .env("CI_CACHE_ROOT", root.join("targets"))
            .env("CARGO_TARGET_DIR", root.join("targets"))
            .env("CI_TIMEOUT", "60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for(&root.join("ready"), &mut child);
        (temp, child)
    }

    #[test]
    fn a_second_signal_ends_the_teardown_of_a_check_at_once() {
        let (temp, mut child) = waiting_check(40);
        let root = temp.path();
        signal(&child, "-TERM");
        wait_for(&root.join("stopping"), &mut child);
        thread::sleep(AFTER_ONE_STOP);
        signal(&child, "-TERM");
        assert_ne!(end(child), Some(0));
        assert!(
            log(root).is_empty(),
            "the teardown was cut: {:?}",
            log(root)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_stop_that_reaches_both_processes_of_a_check_counts_once() {
        let (temp, mut child) = waiting_check(2);
        let root = temp.path();
        // The supervised process first, the supervisor (which then closes the pipe) afterwards.
        let id = child.id();
        let supervised = fs::read_to_string(format!("/proc/{id}/task/{id}/children")).unwrap();
        assert!(Command::new("sh")
            .args(["-c", "kill -TERM \"$1\"", "sh"])
            .arg(supervised.split_whitespace().next().unwrap())
            .status()
            .unwrap()
            .success());
        wait_for(&root.join("stopping"), &mut child);
        signal(&child, "-TERM");
        assert_ne!(end(child), Some(0));
        assert_eq!(log(root), ["stopped"]);
    }

    #[test]
    fn a_check_interrupted_during_its_teardown_reports_no_success() {
        let temp = repository(
            &(slow_teardown(2)
                + "[checks.other]\nkind='commands'\nfixtures=['slow']\ncommands=[['true']]\n"),
        );
        let root = temp.path();
        let events = fs::File::create(root.join("events")).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_ccid"))
            .args(["check", "--repo", ".", "--check", "other"])
            .current_dir(root)
            .env(
                "CI_REPOSITORY_URL",
                "https://example.invalid/checks/fixtures",
            )
            .env("CI_CACHE_ROOT", root.join("targets"))
            .env("CARGO_TARGET_DIR", root.join("targets"))
            .env("CI_TIMEOUT", "60")
            .stdout(events.try_clone().unwrap())
            .stderr(events)
            .spawn()
            .unwrap();
        wait_for(&root.join("stopping"), &mut child);
        signal(&child, "-TERM");
        assert_ne!(end(child), Some(0));
        assert_eq!(log(root), ["stopped"], "the teardown ran to its end");
        let events = fs::read_to_string(root.join("events")).unwrap();
        assert!(!events.contains("check-success"), "{events}");
        assert!(events.contains("check other interrupted"), "{events}");
    }

    #[test]
    fn a_teardown_sees_its_own_variables_and_the_earlier_ones_only() {
        // What a teardown finds: the variables, its private directory and the file of its setup.
        let seen = |name: &str| {
            let upper = name.to_uppercase();
            format!(
                "[fixtures.{name}]\nsetup=['sh','-c','echo FIX_{upper}={name} > \"$CCID_FIXTURE_ENV\"']\nteardown=['sh','-c','read line < \"$CCID_FIXTURE_DIR/env\" && echo \"{name}: $line one=${{FIX_ONE:-}} two=${{FIX_TWO:-}}\" >> log']\nenv=['FIX_{upper}']\n"
            )
        };
        let temp = repository(&(seen("one") + &seen("two")));
        let output = run(temp.path(), &["one", "two", "--", "true"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            log(temp.path()),
            [
                "two: FIX_TWO=two one=one two=two",
                "one: FIX_ONE=one one=one two="
            ]
        );
    }
}
