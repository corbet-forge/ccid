//! `ccid check --quick` through the binary: what runs, in which order, and what its exit status is.
use crate::Command;
use std::{fs, path::Path, process::Output};
use tempfile::TempDir;

fn quick(root: &Path, arguments: &[&str], environment: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command
        .args(["check", "--quick", "--repo", ".", "--manifest", "ccid.toml"])
        .args(arguments)
        .current_dir(root)
        .env("CI_TIMEOUT", "60")
        .env("CI_JOBS", "1")
        .env("CI_NIX_JOBS", "1")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CCID_RESULT_CACHE")
        .env_remove("CCID_REMOTE_CACHE")
        .env_remove("CCID_FLEET_FILE")
        .env_remove("CCID_FLEET_DIGEST");
    for (name, value) in environment {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn summary(output: &Output) -> serde_json::Value {
    text(output)
        .0
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["event"] == "quick-summary")
        .unwrap_or_else(|| panic!("no summary: {:?}", text(output)))
}

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// The case the command is for: a package outside the workspace, whose formatting only its own check looks at.
#[test]
fn a_formatting_error_outside_the_workspace_is_found_without_a_build() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname='outer'\nversion='0.1.0'\nedition='2021'\n[workspace]\nexclude=['nested']\n",
    );
    write(root, "src/lib.rs", "pub fn outer() {}\n");
    write(
        root,
        "nested/Cargo.toml",
        "[package]\nname='nested'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    write(root, "nested/src/lib.rs", "pub fn   nested( ) {}\n");
    write(
        root,
        "ccid.toml",
        "schema=1\nproject='quick'\n\
         [checks.test]\nkind='cargo'\n\
         [checks.nested]\nkind='commands'\ncommands=[['cargo','fmt','--manifest-path','nested/Cargo.toml','--check'],['cargo','test','--manifest-path','nested/Cargo.toml']]\n",
    );
    let output = quick(root, &[], &[]);
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(1), "{out}\n{err}");
    assert!(err.contains("check nested failed"), "{err}");
    let summary = summary(&output);
    assert_eq!(summary["ran"], serde_json::json!(["test", "nested"]));
    assert_eq!(summary["failed"], serde_json::json!(["nested"]));
    assert_eq!(
        summary["left_out"],
        serde_json::json!(["test (in part)", "nested (in part)"])
    );
    assert!(!root.join("target").exists(), "nothing was built");
    assert!(!root.join("nested/target").exists(), "nothing was built");
    assert!(!out.contains("\"check-success\""), "never a pass: {out}");
}

/// Stand-ins on `PATH` record what was started; each fails with the status its last argument names.
#[cfg(unix)]
fn stand_ins(root: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    for program in ["cargo", "rustfmt", "ccid"] {
        let path = root.join("bin").join(program);
        write(
            root,
            &format!("bin/{program}"),
            "#!/bin/sh\necho \"${0##*/} $*\" >> \"$LOG\"\nfor last; do :; done\ncase $last in exit*) exit ${last#exit} ;; esac\n",
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap()
    )
}

const ORDERED: &str = "schema=1\nproject='quick'\n\
    [checks.zulu]\nkind='commands'\ncommands=[['rustfmt','--check','exit3'],['rustfmt','--check','after']]\n\
    [checks.heavy]\nkind='commands'\ncommands=[['cargo','build']]\n\
    [checks.mike]\nkind='commands'\nfleet=true\ncommands=[['ccid','first-party']]\n\
    [checks.alpha]\nkind='commands'\ncommands=[['rustfmt','--check','exit4']]\n";

#[test]
#[cfg(unix)]
fn all_run_in_the_declared_order_and_the_first_red_one_gives_the_status() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let path = stand_ins(root);
    write(root, "ccid.toml", ORDERED);
    let log = root.join("log");
    let environment = [("PATH", path.as_str()), ("LOG", log.to_str().unwrap())];
    let output = quick(root, &[], &environment);
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(3), "{out}\n{err}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "rustfmt --check exit3\nrustfmt --check after\nrustfmt --check exit4\n"
    );
    // Without fleet data the check that declares it is red and the rest still runs.
    assert!(err.contains("no fleet data"), "{err}");
    let summary = summary(&output);
    assert_eq!(
        summary["failed"],
        serde_json::json!(["zulu", "mike", "alpha"])
    );
    assert_eq!(summary["left_out"], serde_json::json!(["heavy"]));

    // Selected checks keep the order of the selection; a plan starts nothing.
    fs::remove_file(&log).unwrap();
    let output = quick(root, &["--check", "alpha,zulu", "--plan"], &environment);
    let (out, err) = text(&output);
    assert!(output.status.success(), "{out}\n{err}");
    assert!(!log.exists(), "a plan runs nothing");
    let output = quick(root, &["--check", "alpha,zulu"], &environment);
    assert_eq!(output.status.code(), Some(4), "{:?}", text(&output));
}

#[test]
#[cfg(unix)]
fn a_fleet_check_and_the_standard_check_get_what_they_need() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let path = stand_ins(root);
    write(
        root,
        "ccid.toml",
        "schema=1\nproject='quick'\n[render]\nrender_schema=2\n\
         [checks.fleet]\nkind='commands'\nfleet=true\ncommands=[['ccid','first-party']]\n",
    );
    let channel = concat!(env!("CARGO_MANIFEST_DIR"), "/channel.json");
    let log = root.join("log");
    let output = quick(
        root,
        &[],
        &[
            ("PATH", path.as_str()),
            ("LOG", log.to_str().unwrap()),
            ("CCID_FLEET_FILE", channel),
        ],
    );
    let (out, err) = text(&output);
    assert!(output.status.success(), "{out}\n{err}");
    assert_eq!(
        summary(&output)["ran"],
        serde_json::json!(["fleet", "portable-paths"])
    );
    assert!(fs::read_to_string(&log)
        .unwrap()
        .contains("ccid first-party"));
}

#[test]
fn a_selection_with_nothing_quick_is_no_success() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(
        root,
        "ccid.toml",
        "schema=1\nproject='quick'\n[checks.build]\nkind='commands'\ncommands=[['make']]\n",
    );
    let output = quick(root, &[], &[]);
    assert!(!output.status.success());
    assert!(
        text(&output).1.contains("nothing was checked"),
        "{:?}",
        text(&output)
    );

    let output = quick(root, &[], &[("CI_TIMEOUT", "18446744073709551615")]);
    assert!(
        text(&output).1.contains("out of range"),
        "{:?}",
        text(&output)
    );
}
