//! Tests that skip themselves end as passed, so a stored pass could stand for a run that tested nothing. A run in
//! which a test was skipped is never kept: a check gets [`VARIABLE`], a file to which a test that skips appends
//! `<test>: <why>`, and the lines of its output that say so are collected as well ([`ccidl::notices`]).
//!
//! A caller of ccid that keeps its own record of passes names a file of its own in [`VARIABLE`]: the checks still get
//! ccid's file, and what they reported is added to the caller's ([`tell`]).

use std::{
    fs,
    io::Write,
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

/// The skipped tests a [`report`] names; `None` when it cannot say that there were none.
pub(crate) fn said(report: &Value) -> Option<Vec<String>> {
    let skipped: Vec<String> = report["skipped"]
        .as_array()?
        .iter()
        .filter_map(|line| line.as_str().map(str::to_owned))
        .collect();
    (report["known"] == true || !skipped.is_empty()).then_some(skipped)
}

/// Adds what the run of `check` found to the file a caller named in [`VARIABLE`], whichever way the check was run.
/// `None`: the run does not say, and the caller reads that.
pub(crate) fn tell(file: &Path, check: &str, skipped: Option<&[String]>) -> Result<()> {
    let lines = match skipped {
        Some([]) => return Ok(()),
        Some(skipped) => skipped.to_vec(),
        None => vec![format!(
            "{check}: the run does not say whether a test was skipped"
        )],
    };
    let refused = |why: String| {
        failure(format!(
            "cannot add the skipped tests to {VARIABLE} {}: {why}",
            file.display()
        ))
    };
    // Only a plain file is written to: opening a pipe would wait for a reader, and a link leads elsewhere.
    match fs::symlink_metadata(file) {
        Ok(found) if !found.is_file() => return Err(refused("not a file".to_owned())),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(refused(error.to_string()))
        }
        _ => {}
    }
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .and_then(|mut open| lines.iter().try_for_each(|line| writeln!(open, "{line}")))
        .map_err(|error| refused(error.to_string()))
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
    said(&event["skips"])
}

/// [`from_receipt`] after a cached run. A check answered by a stored verdict has a receipt of its own, and only a run
/// in which no test was skipped is ever stored.
pub(crate) fn answered(root: &Path, check: &str) -> Option<Vec<String>> {
    let text =
        fs::read_to_string(root.join(".ccid/results").join(format!("{check}.jsonl"))).ok()?;
    let stored = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|event| event["event"] == "verdict-hit" && event["check"] == check);
    if stored {
        return Some(Vec::new());
    }
    from_receipt(root, check)
}
