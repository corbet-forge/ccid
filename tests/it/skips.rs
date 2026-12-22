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
