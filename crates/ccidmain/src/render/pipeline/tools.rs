//! The step that finds our tools. The check shim (`forgejo-shim.yml`) chooses ccid from the central channel by digest; this is
//! the same logic for the tools a pipeline runs (`ccid` itself, the release tool, the delivery tool): the channel names a
//! revision and a sha256 per runner class, the runner's tool root holds the binaries, and a binary that does not match its digest
//! is never run. A tool other than ccid is a member of the channel (`tools.<name>` with the same `default` and `classes`).
//!
//! The step exports `CCID_BIN`, `CIDR_BIN` and `CIDD_BIN` (the tools it fetched) and `CIDR_CHANNEL_FILE` (the channel it read)
//! to the steps after it. It holds the job token only to read the channel.

/// The tools a pipeline step may ask for.
pub(super) const KNOWN: [&str; 3] = ["ccid", "cidr", "cidd"];

#[cfg_attr(not(test), allow(dead_code))]
pub(super) const SCRIPT: &str = include_str!("tools.sh");

/// The revision of the release tool (`cidr`) whose command line [`CIDR_FLAGS`] describes. The channel file pins the tool; when its
/// `tools.cidr` names another revision, this table is read again against that tool's `--help` and moved with it (a test holds the two
/// together), so a flag is never rendered that the pinned tool does not have.
#[cfg(test)]
pub(super) const CIDR_REVISION: &str = "6f6f4fd";

/// Every command of the release tool a rendered workflow calls, with every flag it passes, as the tool at [`CIDR_REVISION`] has them.
/// The one declaration of what ccid may render: the generators ask [`cidr_has`] before they render a job that needs a newer flag
/// (`worker publish --to-release` turns on `[deliver] destination = "release"`), and a test checks every
/// flag of every rendered `cidr` call against it.
pub(super) const CIDR_FLAGS: &[(&str, &[&str])] = &[
    ("release platforms", &["--repo", "--program"]),
    ("release preflight", &["--repo", "--program", "--commit"]),
    ("release build", &["--repo", "--program", "--out"]),
    ("release upload", &["--repo", "--program", "--from"]),
    ("release leg fetch", &["--repo", "--program", "--work"]),
    ("release leg run", &["--repo", "--program", "--work"]),
    ("release leg put", &["--repo", "--program", "--work"]),
    ("release stage", &["--repo", "--program", "--work"]),
    ("release seal", &["--repo", "--program", "--work"]),
    ("release promote", &["--repo", "--program", "--work"]),
    (
        "worker build",
        &["--repo-root", "--program", "--commit", "--out"],
    ),
    (
        "worker publish",
        &[
            "--out",
            "--forge",
            "--owner",
            "--to-release",
            "--repo",
            "--program",
            "--commit",
            "--token-file",
        ],
    ),
];

/// Whether the pinned release tool has `command` with `flag`.
pub(super) fn cidr_has(command: &str, flag: &str) -> bool {
    CIDR_FLAGS
        .iter()
        .any(|(name, flags)| *name == command && flags.contains(&flag))
}

/// Every `cidr` call of a rendered workflow that uses a command or a flag `table` does not declare, one line each. A call is a line
/// holding `"$CIDR_BIN" <command words> <flags>`; the command is two words, three for `release leg`.
#[cfg(test)]
pub(super) fn undeclared(text: &str, table: &[(&str, &[&str])]) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("\"$CIDR_BIN\" ") else {
            continue;
        };
        let words: Vec<&str> = rest.split_whitespace().collect();
        let count = if words.first() == Some(&"release") && words.get(1) == Some(&"leg") {
            3
        } else {
            2
        };
        let command = words
            .iter()
            .take(count)
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let Some((_, flags)) = table.iter().find(|(name, _)| *name == command) else {
            found.push(format!("command `{command}`"));
            continue;
        };
        for word in words.iter().skip(count) {
            let flag = word.trim_end_matches(')');
            if flag.starts_with("--") && !flags.contains(&flag) {
                found.push(format!("`{command}` has no flag `{flag}`"));
            }
        }
    }
    found
}

/// The script of the step for `names` from `body`, as run on a runner of `class`.
pub(super) fn script_with(names: &[&str], class: &str, body: &str) -> String {
    debug_assert!(names.iter().all(|name| KNOWN.contains(name)));
    debug_assert!(class
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    body.replace("CCID_CLASS", class)
        .replace("CCID_TOOLS", &names.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_declared_flags_describe_the_pinned_release_tool() {
        // The channel file pins the tool once a release of it is published (`tools.cidr`); the table must describe that revision.
        let channel: serde_json::Value = serde_json::from_slice(
            &std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../channel.json")).unwrap(),
        )
        .unwrap();
        if let Some(revision) = channel["tools"]["cidr"]["default"]["revision"].as_str() {
            assert!(
                revision.starts_with(CIDR_REVISION),
                "channel.json pins cidr {revision}, but CIDR_FLAGS describes {CIDR_REVISION}: read the tool's --help and move the table"
            );
        }
        // The tool publishes a delivery to a release of the repository, which the `release` destination renders.
        assert!(cidr_has("worker publish", "--to-release") && cidr_has("worker publish", "--repo"));
        assert!(cidr_has("worker publish", "--owner"));
    }

    #[test]
    fn every_cidr_call_of_a_golden_workflow_uses_only_declared_commands_and_flags() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/it/fixtures/pipeline");
        let mut calls = 0;
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            calls += text.matches("\"$CIDR_BIN\" ").count();
            assert_eq!(
                undeclared(&text, CIDR_FLAGS),
                Vec::<String>::new(),
                "{}",
                path.display()
            );
        }
        assert!(calls > 10, "{calls}");
    }

    #[test]
    fn a_call_with_an_undeclared_command_or_flag_is_found() {
        let text = "x: \"$CIDR_BIN\" worker publish --out d --to-nowhere\n\"$CIDR_BIN\" release leg run macos --repo . --nope\n\"$CIDR_BIN\" release tap x\nplatforms=$(\"$CIDR_BIN\" release platforms --repo . --program 'p')\n";
        let found = undeclared(text, CIDR_FLAGS);
        assert_eq!(
            found,
            [
                "`worker publish` has no flag `--to-nowhere`",
                "`release leg run` has no flag `--nope`",
                "command `release tap`"
            ]
        );
    }

    #[test]
    fn the_script_names_the_tools_and_the_class_once() {
        let text = script_with(&["ccid", "cidd"], "linux", SCRIPT);
        assert!(text.contains("class='linux'"));
        assert!(text.contains("for tool_name in ccid cidd; do fetch_tool \"$tool_name\"; done"));
        assert!(!text.contains("CCID_CLASS") && !text.contains("CCID_TOOLS"));
    }
}
