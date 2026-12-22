//! A run that says a test was skipped says so in its receipt, which is what keeps it from becoming a reusable pass.
#![cfg(unix)]

use super::Command;
use std::fs;

fn skips_of(command: &str) -> serde_json::Value {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join(".ci")).unwrap();
    fs::write(
        repo.path().join(".ci/ccid.toml"),
        format!("schema = 1\nproject = 'skips'\n[checks.test]\nkind = 'commands'\ncommands = [['sh', '-c', '''{command}''']]\n"),
    )
    .unwrap();
    let receipt = repo.path().join("receipt.jsonl");
    let output = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["check", "--repo", ".", "--check", "test"])
        .current_dir(repo.path())
        .env("CCID_RECEIPT", &receipt)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(receipt).unwrap();
    let event = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["event"] == "check-success")
        .unwrap();
    event["skips"].clone()
}

#[test]
fn a_skip_said_in_the_output_or_in_the_skips_file_is_in_the_receipt() {
    // The file the tests write to is outside the source: an entry there would cost the next run its fresh target.
    assert_eq!(
        skips_of("case \"$CCID_SKIPS\" in \"\" | \"$PWD\"/*) exit 1 ;; esac"),
        serde_json::json!({"known": true, "skipped": []})
    );
    for (command, said) in [
        (
            "echo 'SKIPPED: the tool is not here' >&2",
            "SKIPPED: the tool is not here",
        ),
        (
            "echo 'test live ... skipped, no key'",
            "test live ... skipped, no key",
        ),
        (
            "echo 't_net: no network' >> \"$CCID_SKIPS\"",
            "t_net: no network",
        ),
    ] {
        assert_eq!(
            skips_of(command),
            serde_json::json!({"known": true, "skipped": [said]}),
            "{command}"
        );
    }
}

/// A caller with a record of its own names a file and no receipt: it hears what the check printed and what its tests
/// wrote to their file, which is not the caller's.
#[test]
fn a_caller_that_names_a_file_for_skipped_tests_is_told_there() {
    let repo = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let told = outside.path().join("told");
    fs::create_dir_all(repo.path().join(".ci")).unwrap();
    let command = format!(
        "[ \"$CCID_SKIPS\" != {} ] || exit 1; echo 'SKIPPED: no tool' >&2; echo 't_net: no network' >> \"$CCID_SKIPS\"",
        told.display()
    );
    fs::write(
        repo.path().join(".ci/ccid.toml"),
        format!("schema = 1\nproject = 'skips'\n[checks.test]\nkind = 'commands'\ncommands = [['sh', '-c', '''{command}''']]\n"),
    )
    .unwrap();
    let run = |file: &std::path::Path| {
        let mut ccid = Command::new(env!("CARGO_BIN_EXE_ccid"));
        ccid.args(["check", "--repo", ".", "--check", "test"])
            .current_dir(repo.path())
            .env("CCID_SKIPS", file);
        ccid.output().unwrap()
    };
    fs::write(&told, "from the job: before\n").unwrap();
    let output = run(&told);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&told).unwrap(),
        "from the job: before\nt_net: no network\nSKIPPED: no tool\n"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"known\":true"));
    // A link is not followed: the run fails rather than leave the caller untold.
    let link = outside.path().join("link");
    std::os::unix::fs::symlink(&told, &link).unwrap();
    let output = run(&link);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not a file"));
}

/// What a check can leave where its tests report: no file, and a pipe that nothing ever writes to. Neither says that
/// nothing was skipped, and neither is waited for.
#[test]
fn a_report_that_is_gone_or_no_plain_file_cannot_say() {
    for command in [
        "rm \"$CCID_SKIPS\"",
        "rm \"$CCID_SKIPS\" && mkfifo \"$CCID_SKIPS\"",
    ] {
        assert_eq!(
            skips_of(command),
            serde_json::json!({"known": false, "skipped": []}),
            "{command}"
        );
    }
}

/// A passing test's output is kept by the test harness: a cargo check shows it and reads it, or its skip is lost.
#[test]
fn a_skip_printed_by_a_passing_test_of_a_cargo_check_is_in_the_receipt() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    for (file, content) in [
        (
            "Cargo.toml",
            "[package]\nname='fixture'\nversion='0.0.0'\nedition='2021'\n",
        ),
        (
            "Cargo.lock",
            "version = 4\n[[package]]\nname = \"fixture\"\nversion = \"0.0.0\"\n",
        ),
        (
            "src/lib.rs",
            "#[test]\nfn live() {\n    println!(\"SKIPPED: no key\");\n}\n",
        ),
        (
            ".ci/ccid.toml",
            "schema = 1\nproject = 'skips'\n[checks.test]\nkind = 'cargo'\nactions = ['test']\n",
        ),
    ] {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    let receipt = root.join("receipt.jsonl");
    let target = tempfile::tempdir().unwrap();
    let mut ccid = Command::new(env!("CARGO_BIN_EXE_ccid"));
    ccid.args(["check", "--repo", ".", "--check", "test"])
        .current_dir(root)
        .env("CCID_RECEIPT", &receipt)
        .env("CARGO_TARGET_DIR", target.path())
        .env("CI_TIMEOUT", "300")
        // The job that runs this test may have set them itself.
        .env_remove("RUST_TEST_NOCAPTURE")
        .env_remove("NEXTEST_SUCCESS_OUTPUT");
    let output = ccid.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(receipt).unwrap();
    assert!(text.contains("\"skipped\":[\"SKIPPED: no key\"]"), "{text}");
}
