//! Tests that skip themselves end as passed, so a stored pass could stand for a run that tested nothing. A run in
//! which a test was skipped is never kept: a check gets [`VARIABLE`], a file to which a test that skips appends
//! `<test>: <why>`, and the lines of its output that say so are collected as well ([`ccidl::notices`]).

use std::{
    fs,
    path::{Path, PathBuf},
};

use ccidl::notices::{Notices, MOST_NOTICES};
use serde_json::{json, Value};

use crate::{failure, Result};

pub(crate) const VARIABLE: &str = "CCID_SKIPS";

/// The file the tests of `check` report to, in the job's scratch directory. Never inside the source: a new entry there
/// makes the source count as changed, and the next run would build everything again.
pub(crate) fn file(scratch: &Path, check: &str) -> PathBuf {
    scratch.join("ccid-skips").join(check)
}

/// Before a recorded run: what an earlier run reported is gone.
pub(crate) fn begin(file: &Path) -> Result<()> {
    if let Some(directory) = file.parent() {
        fs::create_dir_all(directory)?;
    }
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failure(format!("cannot empty {}: {error}", file.display()))),
    }
}

/// What the `check-success` event says about skipped tests. `notices` is absent when the output was not watched: the
/// run then cannot say that nothing was skipped.
pub(crate) fn report(file: &Path, notices: Option<&Notices>) -> Value {
    let (written, readable) = match fs::read(file) {
        Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), true),
        Err(error) => (String::new(), error.kind() == std::io::ErrorKind::NotFound),
    };
    let mut skipped: Vec<String> = written
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(found) = notices {
        skipped.extend(
            found
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .cloned(),
        );
    }
    skipped.truncate(MOST_NOTICES);
    json!({"known": readable && notices.is_some(), "skipped": skipped})
}

/// Why the last run of `check` may not be kept, with every line that says a test was skipped (one from [`VARIABLE`]
/// starts with the test's name), or that the run does not say. `None`: nothing was skipped.
pub(crate) fn refusal(root: &Path, check: &str) -> Option<(String, Vec<String>)> {
    match from_receipt(root, check) {
        Some(skipped) if skipped.is_empty() => None,
        Some(skipped) => Some((
            format!(
                "{} line(s) say a test was skipped: {}",
                skipped.len(),
                skipped.join("; ")
            ),
            skipped,
        )),
        None => Some((
            "the run does not say whether a test was skipped".to_owned(),
            Vec::new(),
        )),
    }
}

/// The tests the last successful run of `check` skipped, from its receipt; `None` when the receipt does not say.
pub(crate) fn from_receipt(root: &Path, check: &str) -> Option<Vec<String>> {
    let text =
        fs::read_to_string(root.join(".ccid/results").join(format!("{check}.jsonl"))).ok()?;
    let event = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .rfind(|event| event["event"] == "check-success" && event["check"] == check)?;
    let skipped: Vec<String> = event["skips"]["skipped"]
        .as_array()?
        .iter()
        .filter_map(|line| line.as_str().map(str::to_owned))
        .collect();
    (event["skips"]["known"] == true || !skipped.is_empty()).then_some(skipped)
}
