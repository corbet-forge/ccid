# Compile-cache metrics (`CCID_KACHE_METRICS_DIR`)

The `kache` compiler cache writes one line per compile it served to `events.jsonl` in its runtime directory. ccid puts that
directory in the job's scratch (`<scratch>/kache-run`, or the `KACHE_RUNTIME_DIR` the job names when it lies inside the scratch)
and drops the scratch with the job. Without a reader the numbers are gone, and a cache is ranked by crate counts instead of by the
minutes it saved.

When the runner names a directory in `CCID_KACHE_METRICS_DIR`, ccid reads the events file just before it drops the scratch, counts
the events by `result` (`local_hit`, `remote_hit`, `prefetch_hit`, `miss`, `passthrough`, any other value under its own name), sums
`size`, and writes ONE small JSON file into that directory:

```json
{"job": "test,lint", "repository": "owner/name", "commit": "<40 hex>", "counts": {"local_hit": 120, "remote_hit": 40, "miss": 3}, "bytes": 83886080}
```

- `job` is the checks the run selected, joined by commas; `repository` is `GITHUB_REPOSITORY`, else the last two segments of
  `CI_REPOSITORY_URL`.
- The file is written under a temporary name (`.kache-<nanos>-<pid>.tmp`) and renamed to `kache-<nanos>-<pid>.json`, so a reader
  never sees half a file, and no two runs share a name.
- A missing sink, a missing or unreadable events file, a file with no event that has a `result`, a runtime directory outside the
  scratch, a link that leads out of it, or an unwritable sink write nothing and never fail the job.
- No kache daemon is needed. The variable is read from the process environment and is declared environment of no check, so it
  enters no verdict key.
