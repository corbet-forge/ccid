# Execution and worker contracts

## Worker allocation

`CI_JOBS` is the operator's numeric CPU allocation. Without it, ccid preserves
the worker's `CARGO_BUILD_JOBS`, then reads its affinity/cgroup CPU quota;
without a readable quota it uses at most four
CPUs. `CI_TEST_THREADS` defaults to that allocation. `CI_NIX_JOBS` defaults to
one concurrent derivation using the allocated cores, and can divide the budget
among more derivations. These variables do not change container or host limits.

An explicit `CI_MEMORY_MB` records the scheduler's memory allocation. An
optional `CI_MEMORY_PER_JOB_MB` reduces parallel jobs to fit it. These are
admission inputs, not a replacement for the worker's enclosing memory limit.
`CI_TIMEOUT` is the total selected-check deadline in seconds, default 2700.
Expired commands receive TERM then KILL as a process group.

`job-run` fetches a cargo workspace (a `Cargo.lock` at its root) with `cargo fetch --locked` before a job that
declares checks. That fetch has a limit of its own, `CCID_FETCH_TIMEOUT` seconds (default 600); reaching it ends the
job with `time limit, waiting for a lock that another build holds` (or `waiting for the network or for cargo`) and no
check run. A fetch that fails otherwise is reported and left to the checks. The job does not go offline for it, so a
check may still fetch (a floated dependency) and may still wait for the lock of a `CARGO_HOME` that jobs share.

Package settings including `CARGO_HOME`, `UV_CACHE_DIR`, `BUN_INSTALL_CACHE_DIR`,
and `npm_config_cache` are inherited unchanged. An explicit `CARGO_TARGET_DIR`
(or `CARGO_BUILD_TARGET_DIR`) selects existing compiled outputs. Otherwise targets
live beneath explicitly configured `CI_CACHE_ROOT/targets`, or `CARGO_HOME/targets`
(default `$HOME/.cargo/targets`). The namespace includes canonical forge/owner/repo
identity, not the manifest label. Cargo retains responsibility for compiler,
profile, feature and dependency compatibility; source/tool revisions do not
create new cache namespaces. Existing target trees, downloaded dependencies and
compatible dependency artifacts are never moved or cleared. Verified archives
execute at the locked target's stable `.ccid/source-v1` path; its disposable
contents are replaced for each run and removed on exit.

The job runner supplies `CI_REPOSITORY_URL`, a canonical forge URL without credentials.
Local checks derive identity from Git origin, or use their canonical local path
when no origin exists. The actual target owns `.ccid/lock`, including through
path aliases. That lock covers freshness reconciliation and the selected sequence.
An explicit target is that one directory: another request waits for its holder
until the check's own deadline, then fails. The derived target is a pool: a check
takes the first instance no other check holds, the directory above (instance 0)
or `<directory>.<n>` beside it, and creates the next one when every instance is
busy, so concurrent checks of one repository never wait for each other. Instance 0
is the directory of the layout before instances, so its outputs carry over; a
lone check always lands there. A new instance starts without Cargo's outputs and
the compile cache restores them (its keys name no target path). Nothing removes
an instance; their number is the largest number of checks of the repository that
ran at once on the cache root, and each takes the space of a target. A check
that lands on instance 1 or later reports `target-instance`. A distinct explicit
`CARGO_BUILD_BUILD_DIR` is rejected because its intermediate outputs would bypass
that lock. It is cooperative:
shared writable caches and a shared worker UID are not a security boundary.
Repository scripts that internally change target paths need their own review.

A crash or a power loss can leave build products at their full length that hold
only zero bytes; Cargo compares times and reuses them on every later run. So the
holder of a target directory writes the boot id to `.ccid/boot` and removes it
when it lets go, however the job ends. A mark of another boot means the build in
it never ended: the content is moved to `.ccid/cut-off` (only in a directory
Cargo has built in: it holds `.rustc_info.json` or `CACHEDIR.TAG`), the run reports `target-cut-off` and builds
afresh, and a successful run removes what was set aside. A job that fails or is
killed within one boot keeps its cache. One that was killed outright (no chance to
remove the mark) and is followed by a restart before any other job held the
directory is taken for cut off too: that costs one fresh build. Linux only. Not covered: a crash within
moments after a job ended, before the system has written that job's products
out; the mark is already gone then.

A run that proves a read-set builds from placeholders. It leaves a mark in `.ccid/unproven/`, and when it proved
nothing the next holder of the directory first removes every file that changed since the mark, and reports
`target-unproven` (see `docs/verdicts.md`). `.ccid/toolchains/` names the toolchains with which a run has passed there.

Each invocation owns temporary verification/command directories beneath inherited
`TMPDIR` (or the platform temporary directory), plus the marked stable source
directory under its target. It removes only its own contents on handled exit.
Operators choose disk-backed parents and their orphan lifecycle.
Checked programs create Unix sockets and private state below `TMPDIR`, which
puts two hygiene rules on the scratch root:

1. A socket path holds at most 107 bytes, so the root plus the job directory
   (`ccid-job-XXXXXX`) must leave 64 bytes for the program's own paths; a nested
   worker or `nix-shell` `TMPDIR` can otherwise make a program fail at launch.
2. The root is an owner-only directory (0700) owned by the running user (each job
   directory in it is created 0700 too), and none
   of its resolved ancestors is writable by group or others (sticky bit or not)
   or owned by anyone but root and the user. Tools that vet their state
   directories, such as Arti's `fs-mistrust`, refuse a state below `/tmp` or a
   Kubernetes `emptyDir` mount, which are world-writable.

The scratch directory is created in the first candidate that passes both rules:
`CCID_SCRATCH_ROOT` (a root the platform provides; ccid creates it owner-only
when absent, one level deep and never recursively), `XDG_RUNTIME_DIR`, the
inherited `TMPDIR`, then the short per-user base `/tmp/c<uid>` (created
owner-only; an existing path is used only as a real directory owned by the same
user without group or other access). Links are resolved first, so the ancestors
examined are those of the real directory. When no candidate passes, the scratch
keeps the earlier behaviour: beneath the inherited parent while it leaves 64
bytes, otherwise one level below the short base, otherwise the inherited
parent; it never fails the run. Every run logs one `scratch-root` event naming
the chosen directory, its source, whether it satisfies the rules (`hygienic`)
and each rejected candidate with the reason. `TMPDIR` is never a cache key
input, and `CCID_SCRATCH_ROOT` is not one either, so the location does not
change any result key. The stable Cargo scratch (`/tmp/ccid-<16 hex>`) is a
fixed deterministic path and is not affected.
ccid does not clear pre-existing scratch. Unix outer-process SIGKILL is covered
by the supervisor described below; killing that supervisor or losing the host
can still leave scratch behind.

Optional `CI_MIN_AVAILABLE_MB` enables Linux admission using `MemAvailable` and
cgroup-v2 headroom. It reserves that amount and caps `CI_MEMORY_MB` to the remainder;
`CI_MEMORY_PER_JOB_MB` then bounds jobs. Insufficient headroom fails before checks.
The supplied Linux Forgejo Actions adapter defaults the reserve to 8192 MiB.
Swap occupancy alone is never a gate. This is a point-in-time check, not a memory
reservation or replacement for the runner's concurrent-job policy.

### Pressure gates

Two gates read the host's pressure stall information before a check's commands start, each
only when its variable is set, and both independent of the reservation above:

- **Memory** (`CI_MEMORY_GATE=cida`, or `CI_MAX_MEMORY_PSI_AVG60`, or either
  `CIDA_ADMIT_PRESSURE_AVG60_GATE` / `CIDA_ADMIT_PRESSURE_AVG10_GATE`): the single
  authoritative decision of the `cida` crate's `admit` gate (`cida::admit::decide`),
  instead of a second hardcoded guard here. Its defaults are `some avg60` 1.0 % and
  `some avg10` 5.0 % of `/proc/pressure/memory`, refaults 500 per second and
  swap-outs 1000 per second (each refusing only together with real pressure at the
  avg10 gate), a 16384 MiB reserve, and a 3072 MiB default peak; every limit is
  settable with the corresponding `CIDA_ADMIT_*` variable (for example
  `CIDA_ADMIT_PRESSURE_AVG60_GATE`, `CIDA_ADMIT_RESERVE_MIB`,
  `CIDA_ADMIT_DEFAULT_PEAK_MIB`), and `CI_MAX_MEMORY_PSI_AVG60` /
  `CI_MAX_MEMORY_PSI_AVG10` override the two pressure gates on top. The class is
  `CI_MEMORY_CLASS` (default `ci`), one start is wanted, and the peak comes from
  `CI_MEMORY_PEAK_MIB`, else from the `CIDA_ADMIT_STATE` peaks file, else the
  default; live reservations in that state directory count against the budget.
  Allowed at the first reading, the check starts at once without the release gate.
  Refused, it reports `memory-pressure-wait` and polls every 10 seconds (a rolling
  probe, so no extra sleep per tick) for up to `CI_ADMISSION_WAIT_SECONDS`
  (default 0); once allowed it takes `.memory-gate` non-blocking, re-reads and
  re-decides inside it, and keeps it 10 seconds in the background, so waiting
  checks are released one at a time. When the wait runs out the check **starts
  anyway**, exactly as the legacy gate below. Every check reports one
  `memory-pressure` event with `gate: "cida"`, `avg10_limit`, `avg60_limit`,
  `some_avg10` / `last_some_avg10`, `some_avg60` / `last_some_avg60`, `reasons`,
  `waited_seconds`, `passage` (`clear`, `released` or `expired`) and `paced`.
  An unreadable probe or an invalid configuration (including any
  `CI_MEMORY_GATE` other than `cida`) fails closed at once, never a wait.
  Configuring this gate off Linux fails closed with
  `Configured memory pressure admission requires Linux`.
- **Memory, legacy** (`CI_MAX_MEMORY_PSI_AVG10` only, greater than 0 and at most 100):
  `some avg10` of `/proc/pressure/memory`, the share of the last ten seconds in which at least one task stalled
  on memory (reclaim, refaults, swap-in). `some` and not `full`: on a many-core host `full`
  (every task stalled at the same time) stays near zero until the host already thrashes. Swap
  that is merely occupied stalls nobody and holds no check back. Below the limit the check
  starts at once. At or above it, the check waits, reading again every 10 seconds, for up to
  `CI_ADMISSION_WAIT_SECONDS` (default 0). Once a reading is below the limit, waiting checks are
  released one at a time: each takes `.memory-gate` in the admission directory (`CI_ADMISSION_DIR`,
  shared by every job of the host) without blocking, reads the pressure again inside it and keeps it
  for 10 seconds (the window of the reading) after it starts, so the checks that waited do not all
  start at the instant the pressure dips. When the wait runs out the check **starts anyway**: this
  gate delays work, it never fails a check because the host is busy; the hard side under memory
  pressure is the host's out-of-memory policy. It neither reserves memory nor lowers a check's
  threads. Every check reports one `memory-pressure` event (`limit`, `some_avg10` at the first
  reading, `last_some_avg10`, `waited_seconds`, `passage`: `clear`, `released` or `expired`, and
  `paced`: whether the release gate was usable); a check that has to wait reports
  `memory-pressure-wait` first. An unreadable or invalid pressure file fails the check (a configured
  gate never passes on data it cannot read), and so does an invalid limit.
- **I/O** (`CI_MAX_IO_PSI_AVG10`): `full avg10` of `/proc/pressure/io`. At or above the limit the
  check waits as above and, when the wait runs out, fails (`I/O admission refused`).

The memory gate comes first, then the I/O gate and the reservation share what is left of
`CI_ADMISSION_WAIT_SECONDS`. The time a check waits counts against its `CI_TIMEOUT`. The gate is per
check, not per tool: every command the check runs (cargo, Nix builds, node, tests) starts after it.
A check that runs in a cached task (`ccid cached`) passes the gate there, so the task receives the
variables as forwarded runner plumbing.

## Pinned source and bootstrap

Adapters of a repository on its own pin (no `render_schema`) pin an exact ccid Git commit in a literal `CCID_REVISION` step
environment value, never a branch. The dispatcher
stages a Git archive for that commit plus its SHA-256, separately from the
repository source archive. The adapter checks both the tool archive SHA-256
and `git get-tar-commit-id` against its literal pin before extracting the tool.
The dispatcher also supplies `CI_TOOL_BINARY` and `CI_TOOL_BINARY_SHA256`.
The adapter verifies the binary digest and requires `source-revision` to equal
its literal pin before running the combined verified archive check:

```sh
"$CI_TOOL_BINARY" check \
  --archive "$SOURCE_ARCHIVE" --sha256 "$SOURCE_SHA256" \
  --commit "$CI_COMMIT_SHA" --check "$CHECKS"
```

Archive checks require `CI_REPOSITORY_URL` and an explicit inherited Cargo home or
target-cache root; they never fall back to a disposable job HOME. They own their source directory,
verify the archive digest and embedded Git commit using a private archive
snapshot, and reject escaping links, cycles and special files before extraction.
The standalone `verify-source` interface remains available without cache reuse.

Under the target lock, archive checks compare the canonical source root plus source
bytes, type, mode and directory membership with `.ccid/source-state.json`.
Unchanged regular files/directories reuse their recorded mtimes only at the same
canonical source root. Stable-path execution preserves compiled paths such as
`CARGO_MANIFEST_DIR` and allows unchanged workspace artifacts to stay fresh.
Moving the target or using a resolver candidate still invalidates those paths.
Changed inputs get fresh mtimes,
including rollback to an older Git revision. Symlink mtimes remain freshly
extracted, which can cause extra work. Metadata written before source-root tracking
is treated as nonmatching rather than failing the check. Local `check --repo` never
changes source timestamps and invalidates archive freshness metadata before using
the same target.

Old freshness metadata is removed before reuse. Only successful checks whose
source remains unchanged publish new metadata atomically. Failure, interruption,
or source mutation leaves compiled outputs intact but no reusable freshness state.
The Cargo fixture covers a runtime input found through compile-time
`CARGO_MANIFEST_DIR` across repeated disposable extractions, changed content,
older revision rollback, directory membership/deletion, build-script inputs,
failure and source mutation. A unit fixture preserves same-root reuse coverage.
This does not compensate for undeclared inputs in repository build scripts.
The caller must stage
submodule/LFS/dependency source closures separately; a root Git archive does
not magically contain them. Workflow configuration may still come from a forge.
Native macOS/Windows/ARM, physical accelerator and release-trust gates retain
their own identities and evidence.


## Building and platform evidence

CI builds the tool as an ordinary repository job: `compile` builds the release
binary from the exact commit on the worker, `verify` runs formatting, Clippy with
warnings denied and the test suite on the same release profile. The binary of a
commit is published once to the forge's generic package registry (`cfrg release`),
immutable per commit and fetched by URL and sha256; its `receipt.json` binds the
source revision, target triple and binary digest. A consumer verifies the receipt
and `source-revision` before it uses the binary, and only for the exact source,
checks and Linux environment it records. This is a Linux lane, not native
macOS/Windows evidence.

The release binary is built by `.ci/release.sh` in the CI environment (the job
image or a CI check-shell), never on a developer host: `cfrg release publish`
refuses a Linux ELF whose program interpreter is not a Nix store path, because a
host build may link a newer glibc than the job image runs. Run the script with
`CCID_RELEASE_DRY_RUN=1` to print the URL, sha256 and size of the publication
without uploading. A real publication needs `CFRG_RELEASE_TOKEN`; the same
script then prints the digest that `channel.json` must name.

A conflicting existing artifact is never overwritten. Consumers verify and
reuse this artifact; they do not compile ccid per repository.

Linux uses owned process groups for handled cancellation and deadlines. The
host-native GNU binary may depend on its build host's runtime paths; it is not
advertised as a portable musl release. macOS shares the Unix implementation but
requires a native build and validation before a platform success claim.

Unix check execution uses a short-lived supervisor in a separate process group.
Its parent holds a pipe open; EOF triggers the existing command-group cleanup,
including the ten-second TERM grace period before KILL. This allows cleanup
after the enclosing executor kills the outer CLI process with SIGKILL, as a
runner's local backend can do. Commands receive null stdin and cannot retain the
parent's liveness pipe. Plans do not spawn a supervisor.

Killing the supervisor itself is uncatchable, and a command that deliberately
escapes its owned process group requires an external job isolation boundary.
Verify cancellation through the actual executor; a `killed` pipeline status
alone does not prove that its descendants stopped.

Default Windows builds support inspection (`source-revision` and `check --plan`)
and refuse check execution. The `windows-experimental` Cargo feature selects a
Windows-only Tokio backend with a suspended child assigned to an owned Job
Object and kill-on-close enabled before it resumes. Native tests must prove
normal exit, timeout, Ctrl-C, parent-exits-first and forced runner termination
before this backend becomes the default. This is an implementation available
for validation, not a Windows success claim. Nix checks explicitly require a
supported Nix host. No macOS or Windows hosted build is triggered by this repo.

See the [code quality baseline](docs/code-quality.md) for enforced checks and review principles.

## Shared verdicts

`ccid cached` first consults the content-keyed verdict store
(`CCID_RESULT_CACHE/verdicts/`) that a land gate and CI share. The key is the tree's content,
the resolved git-dependency commits, the tool bytes, the shared profile, the check declaration
and declared environment, and the verdict epoch; CI accepts only an exact full-key match whose
producing binary is on the release channel. A check's declared `cache_outputs` are stored
content-addressed beside the verdict store and indexed by the same key; a hit restores them
byte-for-byte, and a hit whose outputs cannot be restored becomes a miss. `--plan` reports each
check's verdict and bypass reason without running, and `ccid job-run --local --source <dir>
--sha <commit>` runs exactly CI's job against an existing export. The interface is
[docs/verdicts.md](verdicts.md).

## Incremental compilation

Every cargo check gets `CARGO_INCREMENTAL=1` unless the job sets `CARGO_INCREMENTAL` itself. Incremental compilation stays
on everywhere, CI included: under `CI=true` Cargo builds workspace members non-incrementally even when the profile asks for
incremental builds. That setting is part of a unit's `-C metadata`, so without the variable a CI build of a PATH crate never
had the key of the same crate built in a lane. The environment wins over both the CI default and the profile, and the shared
profile (`profiles/dev.toml`) never sets `incremental = false` (a test asserts it). Cargo applies incremental compilation to
workspace members only, so registry and git dependencies stay non-incremental and keep their compile-cache hits. ccid never
removes incremental state: a build cache is never deleted to free space (the former 2048 MiB cap, `CCID_INCREMENTAL_CAP_MB`,
is gone). Pinned (schema 1) workflows carry the same `CARGO_INCREMENTAL: "1"` in their workflow environment. Debug
information stays off (`CARGO_PROFILE_*_DEBUG` is the job's declaration).
