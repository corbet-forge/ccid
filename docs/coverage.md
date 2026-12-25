# Coverage gates

`ccid coverage run` produces the three reports of one `cargo llvm-cov`
execution and runs the declared gates on them. `ccid coverage gate` and
`ccid coverage totals` evaluate reports a repository produced itself;
`ccid coverage floor` judges or writes the floor of reports made the same
way, and `ccid coverage diff` judges the changed lines of reports made the
same way.

## Run

```sh
ccid coverage run [--target native] [--repo .] [--manifest .ci/ccid.toml]
```

One run, in `--repo`:

1. the nightly toolchain: `rustup which --toolchain nightly rustc` and
   `... cargo`. Every child gets `RUSTC`, `CARGO`, `RUSTUP_TOOLCHAIN=nightly`
   and the nightly bin directory first on `PATH`, so cargo-llvm-cov's own
   compiler calls stay on nightly. `<cargo> llvm-cov --version` must succeed;
2. a private `CARGO_TARGET_DIR` created under `TMPDIR` (else the platform
   default), refused as `unsafe coverage target` when that directory is inside
   `--repo` (the staged copy when the run floated), and removed afterwards in
   every case; `CARGO_BUILD_TARGET_DIR` and `CARGO_LLVM_COV_TARGET_DIR` are
   removed from the children's environment;
3. one instrumented execution and two reports of it:

   ```sh
   <cargo> llvm-cov --locked <llvm_cov> --json --output-path coverage.json
   <cargo> llvm-cov report --locked <report> --lcov --output-path coverage.lcov
   <cargo> llvm-cov report --locked <report> <text> --text --output-path coverage.txt
   ```

   Reports left by an earlier run are removed first, so a gate never reads a
   stale one. They are the check's `cache_outputs`;
4. the gates in `gates` order, in-process, each reading the same three
   reports, with the manifest's exclusions and `--target`.

`[coverage]` keys of the run, all optional; the defaults are the arguments of
the shared verify scripts:

| Key | Default | Meaning |
|---|---|---|
| `llvm_cov` | `["--workspace", "--all-features", "--branch", "--no-cfg-coverage", "--no-cfg-coverage-nightly", "--ignore-filename-regex", "/tests/"]` | Arguments of the execution |
| `report` | `["--branch", "--ignore-filename-regex", "/tests/"]` | Arguments of both reports |
| `text` | `[]` | Extra arguments of the text report only (for example `["--show-instantiations"]`) |
| `gates` | `["source"]` | Ordered subset of `"totals"`, `"source"`, `"floor"`, `"paths"`, `"diff"`; empty, unknown or repeated names are refused; `"source"` and `"floor"` cannot run together, and neither can `"source"` and `"diff"` |
| `full` | none | The paths gate's files or folders that must be covered completely, relative to `--repo`; needs `"paths"` in `gates`, and `"paths"` needs `full` |
| `require_sources` | none | Every `**/*.rs` below this directory (relative to `--repo`) must be measured, unless its syntax holds no code (see below); needs `"totals"`, `"floor"`, `"paths"` or `"diff"` in `gates`; holds next to exclusions, which the totals gate accounts for (see [Totals gate](#totals-gate) and [Floor gate](#floor-gate)) |
| `wasm` | none | `[coverage.wasm]`: see below |
| `artifacts` | `false` | Copy the reports that exist to `$ARTIFACT_ROOT` after the run, also on failure |

Arguments the run sets itself (`--json`, `--lcov`, `--text`, `--html`,
`--cobertura`, `--codecov`, `--output-path`, `--output-dir`, `--no-report`,
`--locked`, `--target-dir`) are refused in `llvm_cov`, `report` and `text`.
Both gates of one repository read the reports of the one execution; there is
never a second build for the second gate. A manifest without these keys keys
and renders exactly as before.

A production source no report mentions is refused by `diff` (when changed or
new), by `paths` (below a `full` folder) and by `require_sources` next to a
new gate, unless its syntax holds no code: it parses, and no function with a
body, closure, macro call, async block or attribute macro (on an item, an
associated constant or type, a `use`, an `extern` block or a function in it,
or the file itself) stands outside
`#[cfg(test)]`. Derives and the language's own attributes are no code. Beside a
derive, an attribute of one segment is taken for a helper of it: that is a
guess, and it can excuse a file whose attribute is in fact a macro that writes
code. A `macro_rules!` definition is no code, nor are `cfg!`, `column!`,
`concat!`, `env!`, `file!`, `include_bytes!`, `include_str!`, `line!`,
`module_path!`, `option_env!` and `stringify!` in the value of a constant or a
static; every other macro call is code. For these three, `examples/` and
`benches/` are no production source, as `tests/` is not: cargo-llvm-cov leaves
them out of its report. A file built for one platform only is refused when
changed, and `--ignore-filename-regex` is the way to declare it.
`#[cfg(windows)]` excuses nothing, and a file that does not parse is
refused. A run judges this against the union of the files both executions
mention, `diff` and `paths` included, after both passed their gates; `gate`,
`floor` and `diff` on finished reports know only their own reports.

Outcomes: gate output on stdout as below; a failing tool prints
`ccid coverage run: <command> failed (exit N)` and exits 1, the first gate
refusal prints `Coverage gate: <message>` and exits 1. An invalid `[coverage]`,
a missing nightly or cargo-llvm-cov, an unsafe target directory, and
`artifacts = true` with `ARTIFACT_ROOT` unset, relative or inside `--repo`
exit 2 before anything runs. A signal stops the run after the current tool and
still removes the target directory.

### The wasm execution

```toml
[coverage.wasm]
command = ["bash", ".ci/wasm-coverage.sh"]
```

After the native gates passed, `command` runs in the repository root (nightly toolchain first on `PATH`,
`CARGO_TARGET_DIR` removed so the wasm tests build their own tree) with `CCID_COVERAGE_OUT`, a private
directory ccid removes afterwards. The command runs the wasm tests instrumented (the repository owns the
browser runner and its fixtures, see [fixtures.md](fixtures.md)) and writes `coverage.json`,
`coverage.lcov` and `coverage.txt` there. The same `gates` read them with target `wasm`: an exclusion with
`targets = ["wasm"]` applies to this execution, one with `["native"]` does not, and each execution is
judged by its own reports. A line that only the wasm tests reach therefore no longer has to be excluded
from the native run, and the repository needs no separate wasm gate. The native execution must pass first;
a failing command or gate is exit 1. `[coverage.wasm]` needs `--target native` (the default).

### Several runs: `runs`

```toml
[coverage.wasm]
runs = [
  ["cargo", "llvm-cov", "test", "--no-report", "--coverage-target-only", "--locked", "--branch",
   "--target", "wasm32-unknown-unknown", "-p", "store"],
  ["bash", ".ci/pages.sh", "--coverage"],
]
ignore = "/native-only/"   # optional
```

`command` and `runs` exclude each other; `command` writes its own reports, `runs` leaves them to ccid. Each
run gets the environment below, one private `CARGO_LLVM_COV_TARGET_DIR` (removed afterwards) and the
runner; the first failing run ends the check. Then ccid writes one report over all runs
(`cargo llvm-cov report --locked --branch --target wasm32-unknown-unknown`, with the `text` arguments on the
text report), leaving out `/tests/`, `/tests.rs` and `ignore`.

Each run and each of these reports has a process group of its own: a signal ends the whole group
(`SIGTERM`, ten seconds, `SIGKILL`) at once, not after the current tool, and the private target directory
is removed.

A gate must not pass on less data than was asked for, so after each run ccid demands:

- a new profile of a wasm program (a 32-bit LLVM raw profile; one of a build script does not count);
- every profile of the earlier runs still unchanged: give each `cargo llvm-cov test` `--no-report`,
  without which it removes them.

One run that drives several test programs is judged as a whole.

| Variable of `runs` | Default (a value the caller has set wins) |
|---|---|
| `PATH` | the test runner of the `wasm-bindgen` version in `Cargo.lock`: the one of `PATH` when it has that version, else fetched and put first. With a runner of the caller's own, nothing is fetched and the lock needs no `wasm-bindgen` |
| `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS` | `-Zno-profiler-runtime -Clink-args=--no-gc-sections --cfg=owned_browser_coverage` |
| `WASM_BINDGEN_TEST_ONLY_WEB`, `WASM_BINDGEN_SPLIT_LINKED_MODULES` | `1` |
| `WASM_BINDGEN_TEST_TIMEOUT` | `300` |

For `command` and `runs` alike: `CC_wasm32_unknown_unknown=clang`, `CARGO_INCREMENTAL=0` and `CHROME_BIN`
(`chromium` of `PATH`). A variable for one run only goes in front of it (`["env", "NAME=value", ...]`).

### The runner

The command's environment carries `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=<ccid> coverage wasm-runner`
unless the repository already sets it. The stock headless `wasm-bindgen-test-runner` closes the browser
when the test summary appears, before the page uploads its profile, so no profraw is written (verified
with wasm-bindgen-test 0.3.78: 0 of 4 runs). The runner starts the upstream server interactively, drives
headless Chrome through chromedriver (`CHROMEDRIVER`, default `chromedriver` on `PATH`; `CHROME_BIN` selects
the browser), waits up to 120 s for `test result: ok. N passed` (N > 0), captures the profile through
`__owned_test_cov_dump` and `__owned_test_module_signature` of the repository's test-only runtime
(`minicov` from its master branch; the crates.io 0.3.8 trips a memory fault when the profile is written),
uploads it to the upstream server and exits non-zero on failed tests, a refused upload or the deadline.
The tools it needs are declared in `[runtime] tools` (`chromium`, `chromedriver`, `cargo-llvm-cov`,
`wasm-bindgen-cli`). The runtime crate and the rustflags
`-Zno-profiler-runtime -Clink-args=--no-gc-sections --cfg=owned_browser_coverage` stay in the repository.

```toml
[runtime]
tools = ["chromium", "chromedriver", "cargo-llvm-cov", "wasm-bindgen-cli"]

[coverage.wasm]
command = ["bash", ".ci/wasm-coverage.sh"]   # exports the rustflags, then runs cargo llvm-cov test --target wasm32-unknown-unknown
```

## Source gate

```sh
ccid coverage gate <LCOV> <JSON> <ANNOTATED> [TARGET]
```

`LCOV` comes from `cargo llvm-cov report --lcov`, `JSON` from
`cargo llvm-cov --json`, `ANNOTATED` from `cargo llvm-cov report --text`; all
three must describe the same execution. `TARGET` defaults to `native`.

The gate cross-checks the three reports exactly:

- every raw JSON file maps to one repository-relative production Rust source
  (`.rs`, outside `tests/` and `target/`);
- every LCOV record belongs to a known file, with duplicate, negative and
  out-of-range counters refused;
- each file's `LF`/`LH`/`BRF`/`BRH` summaries match the raw export, except
  that a file without emitted branches and a zero branch summary needs no
  `BRF`/`BRH` records (LLVM counts generic copies the merged records omit);
- the expected branch locations are twice the distinct JSON branch locations
  per line. When the export carries function records (`cargo llvm-cov --json`
  always does), the locations are those of `functions[].branches` naming the
  file: LLVM's JSON exporter lists every branch region of a file in
  `files[].branches`, including regions whose two counters are both folded to
  the constant zero, while the per-function lists and the LCOV exporter drop
  exactly those regions with the same filter (`!TrueFolded || !FalseFolded`).
  rustc emits such regions for every branch of a function it instrumented but
  never generated code for, such as an uninstantiated generic. Every
  per-function location must also be a per-file location, and every per-file
  location the function records omit must be unexecuted (both counts zero)
  and start on a line LCOV reports with count zero, else `Missing emitted
  branch locations`. The line condition leaves the omitted code to the line
  gate: an uninstantiated function's lines are uncovered and refused unless a
  reviewed exclusion names them, and a folded region on an executed line (a
  never-called closure beside executed code) still refuses. An export without
  function records keeps the per-file locations;
- the annotated report names the same files and lines with consistent hit
  counts; a heading-free annotated report binds only when all three reports
  agree on exactly one production source.

Then every emitted line and branch must be covered, except for exclusions.

Success prints one `Excluded line: <file>:<line> <reason>` or
`Excluded branch: <file>:<line>:<block>:<id> <reason>` line per applied entry,
then `lines: X/Y` (`lines: X/Y; exclusions: N` when the manifest declares at
least one exclusion, with `N` the applied entries) and `branches: X/Y`, and
exits 0. Any refusal, unreadable report or invalid exclusion entry prints
`Coverage gate: <message>` and exits 1.

## Exclusions

Exclusions live only as `[[coverage.exclusions]]` in `.ci/ccid.toml`; a
missing manifest means no exclusions. Every entry is validated on every run,
whatever its targets; then only entries whose `targets` contain the run's
target apply.

| Field | Meaning |
|---|---|
| `file` | Repository-relative production Rust source path |
| `line` | Excluded 1-based line, at least 1 |
| `source` | The stripped source line; exactly one of `source` or `context` |
| `context` | Three unstripped lines: `line - 1`, `line`, `line + 1`; requires `line >= 2` |
| `reason` | Why the exclusion exists; never empty |
| `evidence` | Optional pointer at the reviewed justification |
| `targets` | Targets the entry applies to (`native`, `wasm`, `browser`); default `["native"]` |
| `branch` | Optional exact arm `{ block, id }` with non-negative integers |
| `evidence_sources` | Optional map of repository-relative path to sha256 hex, re-hashed every run |
| `evidence_packages` | Legacy, still validated on read: map of package name to `{ version, source }` of an exact Git revision, matched against `Cargo.lock`. Do not write new ones |
| `evidence_locked` | Optional map of THIRD-PARTY crate name to `{ version, source }` (and optional `checksum`), matched against its `Cargo.lock` entry. Owned crates follow newest main, so a Git source is refused here; a lock refresh that only moves owned crates keeps the exclusion valid, a third-party version change invalidates it |

A line exclusion on a line that has branches is allowed only when every
emitted arm of that line has its own branch exclusion. A branch exclusion
needs its file listed in `evidence_sources`. New evidence pins the repository's own source files there and third-party lock entries in `evidence_locked`, never the hash of `Cargo.lock`; old whole-lock pins keep validating.

## Totals gate

```sh
ccid coverage totals <JSON> [--require-sources <DIR>]
```

Checks exact LLVM line and branch counts per unit: each unit prints
`lines: <covered>/<count>` and `branches: <covered>/<count>`, and any
shortfall refuses. With `--require-sources`, every `**/*.rs` below `DIR`
(resolved against the current directory) must appear among the report's file
names (this command, and a run whose gates
are only `totals` and `source`, excuse no file for holding no code), else `Missing production sources: <sorted absolute paths>`. Refusals
print `Coverage gate: <message>` and exit 1.

Inside `ccid coverage run`, the totals gate accounts for the declared
exclusions when at least one names the run's target (the standalone command
takes none). The raw JSON and LCOV reports of the execution are then
cross-checked as in the source gate, and every exclusion is held to them the
same way: validated, and naming an emitted line or arm the execution left
unexecuted. Per file, the emitted count must equal the executed count plus
the excluded one, for lines and for branch arms, so the excluded lines and
arms are exactly the file's unexecuted ones; otherwise it refuses with
`lines: <file>: <n> uncovered, <m> excluded` (or `branches: ...`). So an
exclusion balances one real gap and never hides a missing file or another
line, and `require_sources` stays meaningful next to approved exclusions.
Each unit then prints `lines: <executed>/<emitted>; excluded: <n>` and
`branches: <executed>/<emitted>; excluded: <n>`.

These counts are the emitted inventory, one per LCOV `DA` line and `BRDA`
arm, which the gate cross-checks against the raw JSON. The JSON summaries
cannot be balanced by excluding lines: they count a line once per function
group that maps it (an async fn and its body closure share lines) and a
group's arms by its best instantiation. On a real report the summary said
3497 lines and 468 arms for 3339 `DA` lines and 468 `BRDA` arms, of which
3317 lines and 399 arms executed but only 367 arms by the summary.

## Floor gate

```sh
ccid coverage floor <LCOV> <JSON> <ANNOTATED> [TARGET]
ccid coverage floor --write <LCOV> <JSON> <ANNOTATED> [TARGET]
```

The three reports are the source gate's and are cross-checked exactly as
there, and the manifest's exclusions apply as there. From the uncovered
lines and branch arms of each file the gate holds the floor file
`.ci/coverage-floor.<target>.tsv` (`TARGET` is `native` by default, `wasm`
for the wasm execution): a first comment line naming the command that
writes it, then one row per source file with a gap, sorted by path,
`<path>TAB<uncovered lines>TAB<uncovered branch arms>` with numbers, never
percentages. A file may not have more uncovered lines or branch arms than
its row says; a file without a row has 0 and 0, so a new file starts at
full coverage.

Every refusal prints `Coverage gate: <message>` and exits 1, naming the
file and both numbers: no floor file (the write command is named); a line
that does not parse; a path twice; a row out of order; a path outside the
repository or not a production Rust source; more gaps than the row says; a
row for a file that exists in the tree, holds code and is not in the report —
"not measured" is never "no gap" (a file whose syntax holds no code has nothing
to measure: its row is dropped like that of a gone file); and a row for a file that no longer exists,
which names `ccid coverage floor --write` as the command that removes it.
Judging writes nothing and prints
`floor: <rows> rows, <lines> uncovered lines, <arms> uncovered branch arms`
on success.

Inside `ccid coverage run` the floor gate first judges as above, without
the `floor: <rows> rows, ...` line. When a file has fewer gaps than its
row, the run plans the lower number; the floor file is written once, after
every gate of the run passed (the wasm stage included), so a failing run
changes no tracked file. It removes a row that reached 0/0, prints one line
per change (`floor: <path>: <old> lines, <old> branch arms -> <new> lines,
<new> branch arms`, `-> removed (fully covered)` or `-> removed (holds no
code)`) and passes; a run that wrote a changed floor also prints
`floor: <floor file> has to be committed`. It never raises a number and
never adds a row, and a row for a file that no longer exists refuses in
a run too. With `require_sources`, every `**/*.rs` below that directory
must be among the measured files, else the run refuses with `Missing
production sources: <paths relative to the repository>` before anything is
written.
A `require_sources` directory that does not exist, or holds no source,
refuses next to the new gates; with only `source` or `totals` a missing
directory stays as before (those messages and the missing-source list
are unchanged). Next to a new gate the comparison is exact:
repository-relative paths are compared whole against the measured files, so
`src/lib.rs` never excuses `a/src/lib.rs`. `ccid coverage floor` takes
`--require-sources`, and otherwise takes `require_sources`
from the manifest, as the run does.

A moved file is judged by its old row: the gate itself recognises the
move with `git diff --find-renames --name-status -z <base>` over the
whole range from the base the diff gate resolves (the flag, else
`CCID_PUSH_BEFORE`, else the merge bases) to the working tree; only
status `R` is a move, a copy leaves the original judged by its own row.
More gaps than the old row says refuses. On a passing run the row is
always written under the new path, also when the numbers are equal:
`floor: <new>: moved from <old> (...)` plus the line that the floor file
has to be committed. `ccid coverage floor --write` prints `moved` only
when the numbers did not rise. Only when no base can be found are
moves unknown: then the floor is judged without moves, and a row whose
file is gone says that no base was found to look for a move, with the
reason.

`ccid coverage floor --write` is the explicit command: it writes the floor
file from the reports with the measured numbers, also raising numbers and
adding new rows, and prints every number that rises (`floor: <path>:
<lines> lines, <arms> branch arms (was ...)`, or `new row ...` for a file
that had none). A row whose file is gone, or holds no code and is not measured, is removed.
The row of an existing file with code that these reports do not measure stays (`floor: <n> rows of existing files
this run did not measure kept`): remove it by hand if the file is meant to
stay unmeasured. When a move is
recognised (see above) and the numbers did not rise, the line prints as
a move (`floor: <new>: moved from <old> (...)`) instead; a rise past the
old row prints as a rise. Floor files with CRLF line endings are read.
`source` and `floor` in `gates` together are refused as an invalid
manifest: full coverage leaves no room for a floor.

The wasm execution runs the same gates with target `wasm` and its own
floor file, `.ci/coverage-floor.wasm.tsv`.

## Diff gate

```sh
ccid coverage diff <LCOV> <JSON> <ANNOTATED> [TARGET] [--base <commit>]
```

The three reports are the source gate's and are cross-checked exactly as
there, and the manifest's exclusions apply as there. From the uncovered
lines and branch arms the gate starts from, every emitted line and every
branch arm on a line added or changed since the base must be covered.

The changed lines come from `git diff --unified=0 --find-renames --relative
<base>` of the working tree in the repository; `diff.renames` and
`diff.interHunkContext` from the repository's own configuration are
overridden, so a copy cannot pass for a rename and hunks do not grow. A
changed or new production source (by the same rule the reports and
exclusions use, with the run's `--ignore-filename-regex` respected) that
no report mentions refuses by name, unless its syntax holds no code; a
renamed file counts only with its changed lines, and a measured source
git does not track counts whole. A file moved from a path that is no
production source (`tests/`, or a path the run ignores) to one that is
counts as new: every line.

A named base, `--base`, else `CCID_PUSH_BEFORE` (the commit before the push,
exported by `job-run` for a check with `history`), is never replaced by a
guess. An ancestor of `HEAD` is the base. A commit that is there but no
ancestor (a forced push) gives its merge base with `HEAD`. A commit that is
not there refuses by name. All zeros (a new branch) is the merge base with the
default branch (`origin/HEAD`, else `origin/main`), refused when the checkout
has none. An empty variable names nothing. Only when nothing is named is the
base that merge base, and, when it is `HEAD` or there is none, the first
parent. The very first commit of a repository is judged whole (a shallow
checkout that hides the parent refuses). A named base that comes to `HEAD`
with no production source changed or untracked refuses: there is nothing to
judge (a changed lock file, text or test is nothing to look at). A shallow
checkout without a merge base refuses when nothing is named, since only its tip
could be seen: declare `history = true` on the check, or pass `--base`. A
submodule is not compared with the base: a changed one is not looked at, and
a source in one that the reports measure counts whole. A rewound branch
(`HEAD` is behind the named commit) passes and says that nothing new came in.
A new branch whose `HEAD` the default branch already holds refuses, because the
first push of a default branch looks the same: push a commit, or name a base
with `--base`. The gate fetches nothing; `job-run` fetches the
replaced tip of a forced push and, where the event names no previous tip, the
default branch. A manifest whose `[coverage]` names `diff` needs a check
running `ccid coverage run` to declare `history`, or the manifest is refused.
Inside `ccid coverage run` there is no flag, so `CCID_PUSH_BEFORE` and
the merge bases decide. The gate judges one push: a line a red push left
uncovered is not judged again by the next one, and `floor` is what catches it.
A number raised by hand in a floor file is seen in review, not by the gate. Known limit: lines that only a macro
expansion or a `#[derive]` emits, mapped to an unchanged definition line,
are not judged by this line-only gate.

Refusals, all exit 1 naming the reason: git absent or failing; a base that
is not a commit of this repository; no base at all; an unparseable diff. A
quoted path refuses only when it ends in `.rs"`; other quoted paths are
skipped with their hunks. "Cannot tell" is never "nothing changed". A
refusal from the reports names each file with its uncovered changed lines,
sorted, a line with several arms once. Success prints which base was used
(12 characters), where it came from (`--base`, `CCID_PUSH_BEFORE`, merge
base, first parent, first commit, or a rewind), and how many changed lines and branch arms were
judged: `diff: base <12 characters> (<source>) (<n> changed lines, <m>
changed branch arms judged)`. Inside `ccid coverage run` the diff gate
runs with every other gate; with `source` it is refused as an invalid
manifest, for the same reason as `floor`: full coverage leaves no room for
a diff gate.

## Paths gate

```toml
[coverage]
gates = ["paths", "floor"]
full = ["src/core", "src/seal.rs"]
```

Folders or files, relative to the repository, that must be covered
completely: every emitted line and branch arm of every measured file they
name, exclusions allowed as in the source gate. Every production source
below a folder in `full` has to be measured, unless its syntax holds no
code. An empty `full` is an invalid manifest. An
entry that matches no measured file refuses, as does an entry outside
the repository. Success
prints `paths: <n> files fully covered`; a gap refuses with the file, both
numbers and the entry that required it, exit 1. `full` without `"paths"` in
`gates`, or `"paths"` without `full`, is an invalid manifest (exit 2), as
`require_sources` is today. The gate runs in any order and combination
that makes sense with `totals` or `floor`, and also with `source`; the
wasm execution runs it with target `wasm`.

## Converter

```sh
ccid coverage convert-exclusions --from <legacy.json> [--default-targets native[,wasm]]
```

Converts a legacy exclusion JSON list to `[[coverage.exclusions]]` TOML on
stdout, for a mechanical move into `.ci/ccid.toml`:

- entries with `file` keep `file`, `line`, `source`, `reason`, `evidence`,
  `branch`, `evidence_sources`, `evidence_packages`, `evidence_locked`; `target = "x"` becomes
  `targets = ["x"]`, `targets` is kept, otherwise the default targets apply;
- entries with `path` + `context` become `file` + `context`;
- entries with `path` + `source` become `file` + `source`;
- anything else is an error naming the entry index.

Entries keep their input order. The output parses back into
`[[coverage.exclusions]]`.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Gate passed |
| 1 | Gate refusal: stderr is `Coverage gate: <message>` |
| 1 | `coverage run`: a tool failed: stderr is `ccid coverage run: <command> failed (exit N)` |
| 2 | Operational error, including an unparseable manifest: stderr is `ccid coverage: <error>` |

Converting a repository's verify script into declared checks that call `ccid coverage run`: [verify.md](verify.md).
