//! Compile-cache metrics at the end of a job.
//!
//! The `kache` compiler cache records every compile it serves in `events.jsonl` inside its runtime directory, which ccid puts in
//! the job's scratch (`cache::prepare_kache_runtime`) and drops with it. Just before the scratch goes, this reads the file, counts the
//! events by `result` (`local_hit`, `remote_hit`, `prefetch_hit`, `miss`, `passthrough`, ...), sums `size`, and writes ONE small
//! JSON file into the directory the runner names in `CCID_KACHE_METRICS_DIR`:
//!
//! ```json
//! {"job": "test", "repository": "owner/name", "commit": "<sha>", "counts": {"local_hit": 3, "miss": 1}, "bytes": 123456}
//! ```
//!
//! The file is written under a temporary name and renamed, so a reader never sees half a file; its name is unique. Nothing here can
//! fail a job: no sink, no events file, an unreadable or malformed file, an unwritable sink write nothing and say nothing. The
//! variable is read from the process environment and is never declared environment of a check, so it enters no verdict key.

use crate::{value, Environment};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// The directory the runner names for the metrics files.
pub(crate) const SINK_VARIABLE: &str = "CCID_KACHE_METRICS_DIR";
const EVENTS: &str = "events.jsonl";
/// Longest events file that is read, and how deep below the runtime directory it is looked for.
const LIMIT: u64 = 64 * 1024 * 1024;
const DEPTH: usize = 3;

/// What one events file says.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub counts: BTreeMap<String, u64>,
    pub bytes: u64,
}

/// Count the events of a `events.jsonl` text by `result` and sum their `size`; a line that is not a JSON object with a string
/// `result` is skipped.
pub(crate) fn summarize(text: &str) -> Summary {
    let mut summary = Summary::default();
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(result) = event.get("result").and_then(|result| result.as_str()) else {
            continue;
        };
        *summary.counts.entry(result.to_owned()).or_insert(0) += 1;
        summary.bytes += event
            .get("size")
            .and_then(|size| size.as_u64())
            .unwrap_or(0);
    }
    summary
}

/// The `events.jsonl` below `directory` (at most [`DEPTH`] levels down), the first by path order.
fn find_events(directory: &Path, depth: usize) -> Option<PathBuf> {
    let direct = directory.join(EVENTS);
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    let mut children: Vec<PathBuf> = fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    children.sort();
    children
        .into_iter()
        .find_map(|child| find_events(&child, depth - 1))
}

/// The repository as `owner/name`: the runner's `GITHUB_REPOSITORY`, else the last two segments of `CI_REPOSITORY_URL`.
fn repository(environment: &Environment) -> String {
    if let Some(repository) = value(environment, "GITHUB_REPOSITORY") {
        return repository;
    }
    let url = value(environment, "CI_REPOSITORY_URL").unwrap_or_default();
    let url = url.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = url.rsplit('/').take(2).collect();
    match parts.as_slice() {
        [name, owner] if !name.is_empty() && !owner.is_empty() => format!("{owner}/{name}"),
        _ => String::new(),
    }
}

/// Write the report. Returns the path written; every error is the caller's to ignore.
fn write_report(
    sink: &Path,
    job: &str,
    repository: &str,
    commit: &str,
    summary: &Summary,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(sink)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let unique = format!("kache-{nanos}-{}", std::process::id());
    let temporary = sink.join(format!(".{unique}.tmp"));
    let target = sink.join(format!("{unique}.json"));
    let text = serde_json::to_string(&serde_json::json!({
        "job": job,
        "repository": repository,
        "commit": commit,
        "counts": summary.counts,
        "bytes": summary.bytes,
    }))?;
    fs::write(&temporary, format!("{text}\n"))?;
    fs::rename(&temporary, &target).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })?;
    Ok(target)
}

/// Writes the metrics of one job when it is dropped. Declare it after the scratch it reads, so it drops first.
pub(crate) struct JobMetrics {
    scratch: PathBuf,
    runtime: PathBuf,
    sink: Option<PathBuf>,
    job: String,
    repository: String,
    commit: String,
}

impl JobMetrics {
    /// `scratch` is the job's scratch root; the runtime directory is `KACHE_RUNTIME_DIR` when it lies inside it, else
    /// `<scratch>/kache-run`.
    pub(crate) fn new(environment: &Environment, scratch: &Path, job: &str) -> JobMetrics {
        let runtime = value(environment, "KACHE_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.starts_with(scratch))
            .unwrap_or_else(|| scratch.join("kache-run"));
        JobMetrics {
            scratch: scratch.to_owned(),
            runtime,
            sink: value(environment, SINK_VARIABLE)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            job: job.to_owned(),
            repository: repository(environment),
            commit: value(environment, "CI_COMMIT_SHA").unwrap_or_default(),
        }
    }

    fn report(&self) -> Option<PathBuf> {
        let sink = self.sink.as_ref()?;
        let events = find_events(&self.runtime, DEPTH)?;
        // Only what lies inside the job's scratch is read, whatever a link says.
        let events = events.canonicalize().ok()?;
        if !events.starts_with(self.scratch.canonicalize().ok()?) {
            return None;
        }
        let meta = fs::metadata(&events).ok()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return None;
        }
        let text = fs::read_to_string(&events).ok()?;
        let summary = summarize(&text);
        if summary.counts.is_empty() {
            return None;
        }
        write_report(sink, &self.job, &self.repository, &self.commit, &summary).ok()
    }
}

impl Drop for JobMetrics {
    fn drop(&mut self) {
        let _ = self.report();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn environment(pairs: &[(&str, &str)]) -> Environment {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    const EVENTS_TEXT: &str = "{\"result\":\"local_hit\",\"size\":100,\"crate\":\"a\"}\n\
         {\"result\":\"remote_hit\",\"size\":2000}\n\
         {\"result\":\"prefetch_hit\",\"size\":30}\n\
         {\"result\":\"miss\",\"size\":4000}\n\
         {\"result\":\"miss\",\"size\":500}\n\
         {\"result\":\"passthrough\"}\n\
         not json at all\n\
         {\"no_result\":1}\n\
         {\"result\":7}\n";

    #[test]
    fn events_are_counted_by_result_and_their_sizes_summed() {
        let summary = summarize(EVENTS_TEXT);
        assert_eq!(summary.bytes, 100 + 2000 + 30 + 4000 + 500);
        assert_eq!(
            summary.counts,
            BTreeMap::from([
                ("local_hit".to_owned(), 1),
                ("remote_hit".to_owned(), 1),
                ("prefetch_hit".to_owned(), 1),
                ("miss".to_owned(), 2),
                ("passthrough".to_owned(), 1),
            ])
        );
        assert_eq!(summarize(""), Summary::default());
    }

    fn scratch_with_events(text: &str, nested: bool) -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        let runtime = if nested {
            scratch.path().join("kache-run/abc123")
        } else {
            scratch.path().join("kache-run")
        };
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("events.jsonl"), text).unwrap();
        scratch
    }

    fn reports(sink: &Path) -> Vec<serde_json::Value> {
        let mut found: Vec<PathBuf> = fs::read_dir(sink)
            .map(|dir| dir.filter_map(|e| e.ok()).map(|e| e.path()).collect())
            .unwrap_or_default();
        found.sort();
        found
            .iter()
            .map(|path| {
                assert_eq!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("json"),
                    "no temporary file is left: {path:?}"
                );
                serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
            })
            .collect()
    }

    #[test]
    fn a_job_writes_one_report_into_the_sink_when_its_metrics_drop() {
        for nested in [false, true] {
            let scratch = scratch_with_events(EVENTS_TEXT, nested);
            let sink = tempfile::tempdir().unwrap();
            let env = environment(&[
                (SINK_VARIABLE, sink.path().to_str().unwrap()),
                ("GITHUB_REPOSITORY", "owner/name"),
                ("CI_COMMIT_SHA", "abc"),
            ]);
            let metrics = JobMetrics::new(&env, scratch.path(), "test");
            assert!(
                reports(sink.path()).is_empty(),
                "nothing before the job ends"
            );
            drop(metrics);
            let found = reports(sink.path());
            assert_eq!(found.len(), 1, "nested {nested}");
            assert_eq!(found[0]["job"], "test");
            assert_eq!(found[0]["repository"], "owner/name");
            assert_eq!(found[0]["commit"], "abc");
            assert_eq!(found[0]["bytes"], 6630);
            assert_eq!(found[0]["counts"]["miss"], 2);
            assert_eq!(found[0]["counts"]["local_hit"], 1);
        }
    }

    #[test]
    fn the_repository_comes_from_the_url_when_the_runner_does_not_name_it() {
        let env = environment(&[("CI_REPOSITORY_URL", "https://forge.example/owner/name.git")]);
        assert_eq!(repository(&env), "owner/name");
        assert_eq!(repository(&environment(&[])), "");
    }

    #[test]
    fn nothing_is_written_and_nothing_fails_without_a_sink_events_or_a_readable_file() {
        let sink = tempfile::tempdir().unwrap();
        let named = environment(&[(SINK_VARIABLE, sink.path().to_str().unwrap())]);
        // No sink named.
        let scratch = scratch_with_events(EVENTS_TEXT, false);
        drop(JobMetrics::new(&environment(&[]), scratch.path(), "t"));
        // No events file.
        let empty = tempfile::tempdir().unwrap();
        drop(JobMetrics::new(&named, empty.path(), "t"));
        // An events file with no event that has a result, and one that is not text.
        let none = scratch_with_events("{\"x\":1}\n", false);
        drop(JobMetrics::new(&named, none.path(), "t"));
        let binary = tempfile::tempdir().unwrap();
        fs::create_dir_all(binary.path().join("kache-run")).unwrap();
        fs::write(
            binary.path().join("kache-run/events.jsonl"),
            [0xff, 0xfe, 0x00],
        )
        .unwrap();
        drop(JobMetrics::new(&named, binary.path(), "t"));
        // A sink that cannot be created.
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let bad = environment(&[(SINK_VARIABLE, blocked.path().join("sub").to_str().unwrap())]);
        drop(JobMetrics::new(&bad, scratch.path(), "t"));
        assert!(reports(sink.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn only_a_runtime_inside_the_scratch_is_read() {
        let sink = tempfile::tempdir().unwrap();
        let outside = scratch_with_events(EVENTS_TEXT, false);
        let scratch = tempfile::tempdir().unwrap();
        // A KACHE_RUNTIME_DIR outside the scratch is ignored (the default inside it is empty)...
        let env = environment(&[
            (SINK_VARIABLE, sink.path().to_str().unwrap()),
            (
                "KACHE_RUNTIME_DIR",
                outside.path().join("kache-run").to_str().unwrap(),
            ),
        ]);
        drop(JobMetrics::new(&env, scratch.path(), "t"));
        // ...and so is a link that leads out of it.
        fs::create_dir_all(scratch.path().join("kache-run")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("kache-run/events.jsonl"),
            scratch.path().join("kache-run/events.jsonl"),
        )
        .unwrap();
        drop(JobMetrics::new(&env, scratch.path(), "t"));
        assert!(reports(sink.path()).is_empty());
    }

    #[test]
    fn the_sink_is_no_input_of_any_verdict() {
        // A verdict key hashes SEMANTIC_ENV and the check's declared cache_env; the sink is in neither.
        assert!(!cmnp::inputs::SEMANTIC_ENV.contains(&SINK_VARIABLE));
    }

    #[test]
    fn reports_never_share_a_name() {
        let sink = tempfile::tempdir().unwrap();
        let summary = summarize(EVENTS_TEXT);
        let first = write_report(sink.path(), "a", "o/r", "c", &summary).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = write_report(sink.path(), "a", "o/r", "c", &summary).unwrap();
        assert_ne!(first, second);
        assert_eq!(reports(sink.path()).len(), 2);
    }
}
