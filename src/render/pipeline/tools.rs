//! The step that finds our tools. The check shim (`forgejo-shim.yml`) chooses ccid from the central channel by digest; this is
//! the same logic for the tools a pipeline runs (`ccid` itself, the release tool, the delivery tool): the channel names a
//! revision and a sha256 per runner class, the runner's tool root holds the binaries, and a binary that does not match its digest
//! is never run. A tool other than ccid is a member of the channel (`tools.<name>` with the same `default` and `classes`).
//!
//! The step exports `CCID_BIN`, `CIDR_BIN` and `CIDD_BIN` (the tools it fetched) and `CIDR_CHANNEL_FILE` (the channel it read)
//! to the steps after it. It holds the job token only to read the channel.

/// The tools a pipeline step may ask for.
pub(super) const KNOWN: [&str; 3] = ["ccid", "cidr", "cidd"];

const SCRIPT: &str = include_str!("tools.sh");

/// The script of the step for `names`, as run on a runner of `class`.
pub(super) fn script(names: &[&str], class: &str) -> String {
    debug_assert!(names.iter().all(|name| KNOWN.contains(name)));
    debug_assert!(class
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    SCRIPT
        .replace("CCID_CLASS", class)
        .replace("CCID_TOOLS", &names.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_names_the_tools_and_the_class_once() {
        let text = script(&["ccid", "cidd"], "linux");
        assert!(text.contains("class='linux'"));
        assert!(text.contains("for tool_name in ccid cidd; do fetch_tool \"$tool_name\"; done"));
        assert!(!text.contains("CCID_CLASS") && !text.contains("CCID_TOOLS"));
    }
}
