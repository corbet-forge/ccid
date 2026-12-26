# Changelog

## Unreleased

## 0.1.5 — 2026-12-26

- A job in a reused checkout fetches a submodule from the address `.gitmodules` names now, at every level of nesting. It kept the address it was first set up with, so a renamed repository was "not found".
- `ccid lock-refresh` moves the locks of fuzz targets too. A fuzz lock that cannot be resolved is named under `failed` and ends the command non-zero, after the other locks are written. The float and the verdict key still read no fuzz lock. See `docs/lock-refresh.md`.
- `ccid check --quick` runs what of the declared checks needs no build (formatting, advisories, first-party, content pins, portable paths), all of it, and ends with the status of the first failed command. It is no pass of a check. See `docs/quick.md`.
- `ccid render` (and `render --check`) says when two checks run the same tests: the same packages, features, targets and toolchain. A notice, never a failure. See `docs/rendering.md`.
- A check with a measured read-set is no longer skipped when a file appears whose name it would refuse. The verdict key now binds the path and mode of every tracked file, what every tracked link names, the commit of every submodule and which files are empty. A check that opens git's objects or packs is measured as the whole tree. Every narrowed verdict misses once. See `docs/verdicts.md`.
- The run that proves a read-set is watched: it proves nothing when it opened a file outside the read-set, although it passed. A check that refuses a content (`! grep -q refused docs/guide.md`) passes on the placeholder of a file it was not measured with, and a commit with that content was then skipped. It gets no compile cache, so it is made only where the target directory holds a build of the same toolchain; elsewhere the check runs on the whole tree as before (`the build folder is empty`). What it built is removed when it proved nothing. A check that declares a compiler wrapper, or a `rustc-wrapper` or `build-dir` in Cargo's configuration, is neither measured nor proven. Linux only (inotify); elsewhere nothing narrows. See `docs/verdicts.md`.
- The proving run and the traced run of a check get the variables a cached run gets. They had all of the job's, so a check that needs an undeclared one passed there and was skipped where the variable is missing.
- A submodule that is checked out and one that is not are different in every verdict key, and one that holds other files than its commit gets no verdict. A pass made without its files was reused where they are there.
- A tracked file counts whatever its folder is called. One below a folder named `target`, `node_modules`, `.moon` or `.ccid`, and a tracked `moon.yml`, was in no narrowed key, was missing in the proving copy and in the staged copy of a cached cargo check, and was not in the key of the executor's result cache. `.gitignore`, `.gitattributes` and `.gitmodules` are now in every narrowed key.
- The traced run of a check gets no `io_uring`. What a program looks up or opens through one is in no trace, so a file whose size or absence it asked for was missing in the read-set.
- The text a new link gets is no longer taken for a path the check read. A lock file made as a link put its text, often the machine's name, into the measured `cache_inputs`.
- Every key of the executor's result cache now holds a digest of everything git tracks, submodule commits included, whatever the executor itself leaves out. A check over the commit of a submodule was answered with an earlier pass when the files were the same.
- The executor's result cache no longer narrows by `cache_inputs`. When the read-set was stale or the check had been edited, it answered with the pass of an earlier commit, and that pass was stored for the whole tree. A list without a measurement now narrows nothing.
- `VERDICT_EPOCH` is 4: every stored verdict misses once, the false passes above among them.
- Two runs that measure or prove one check's read-set at the same time no longer undo each other: the one that ends later drops its finding (`read-set-superseded`).
- A check that fails while its read-set is being traced runs once more without the tracer, and that run decides; it used to be reported red. Its read-set is refused when it passes. One run traces a check at a time, and two traced runs that are killed end the attempts.
- A traced or proving run changes a check's stored read-set only when its pass was stored: a run with a skipped test, which read less than the check does, could become the check's read-set.
- `ccid cached` reads and stores no pass when `CI_COMMIT_SHA` names a commit whose tree is not the one checked out, or one the checkout does not have. It used to answer with the named commit's pass although the checkout held a further file.
- Three new coverage gates (see `docs/coverage.md`). `floor` holds each file to the uncovered counts in `.ci/coverage-floor.<target>.tsv` and lowers them on a passing run, which then says that the file has to be committed. `paths` requires the manifest's `full` files and folders to be covered completely. `diff` requires every line and branch arm added or changed since the base (`--base`, else `CCID_PUSH_BEFORE`, else the merge base or first parent) to be covered; a named base that is not there refuses. It fetches nothing, so every check that runs it needs `history`. A production source no report mentions is refused by `diff` (when changed or new), by `paths` (below a `full` folder) and by `require_sources` beside them, unless its syntax holds no code; `floor` alone does not refuse it. For these gates `examples/` and `benches/` are no production source, as `tests/` is not. `require_sources` works beside them too, judged once after both stages; `totals` and `source` alone judge as in 0.1.3.
- The refusal for an exercised exclusion now names the file and the line (and the arm of a branch).
- `job-run`, for a job whose check runs the diff gate, fetches the default branch as `origin/HEAD` when the event names no previous tip, and asks for the replaced tip after a forced push.
- New subcommand `ccid fixture-run NAME... -- COMMAND` (unix): one command with declared fixtures started around it and stopped after it, without a check; it exits with the command's status (`128 + signal` when interrupted), keeps standard output to the command and caches nothing. See `docs/fixtures.md`.
- A fixture's `setup` now sees the variables the fixtures started before it exported. A `teardown` now also runs after an interrupt and after the check's time limit (before, it was refused then and the fixture stayed up); after either it has 60 seconds, and a second signal ends it at once. A check interrupted during a teardown reports no success.
- New subcommand `ccid toolchain wasm-test [--in node|browser|both] [--timeout S] -- <cargo test arguments>` (unix): the tests for `wasm32-unknown-unknown` with the test runner of `Cargo.lock`, in Node.js, headless Chrome or both; a missing tool or a run without a passed test fails. A signal, or a killed ccid, ends cargo with everything it started. A `FAILED` summary fails also with exit status 0. See `docs/wasm-test.md`.
- `[coverage.wasm]` takes `runs`, a list of commands, instead of `command`: ccid prepares the environment, runs each, demands a wasm profile of every one and gates one report over all; `ignore` leaves further files out. Every wasm execution now defaults to `CC_wasm32_unknown_unknown=clang`, `CARGO_INCREMENTAL=0` and `CHROME_BIN`. See `docs/coverage.md`.

## 0.1.4 — 2026-12-25

- When the preparation of `[runtime]` is refused by the file system, the message names the file: the lock of the job state, the lock of the toolchains, or the folder it could not create.
- `float` no longer re-chooses the edges of foreign packages whose version does not change: it replaces only the commit behind `#` of a moved source in the copied lock and lets Cargo judge that lock (`cargo update --workspace --locked`); accepted, that is the result. Any refusal falls back to the former `cargo update -p` on the committed lock restored byte for byte, its result standing as Cargo wrote it; in that fallback Cargo may still re-choose edges of foreign packages, as before.

## 0.1.3 — 2026-12-25

- A `nix` check takes the heavy-eval lock as before and then starts through `cida admit run`, its inventory evaluation and its flake check as one program under one admission; a command it starts under the lock has `HEAVY_LOCK_HELD`. Where the gate does not start the command, it runs under the lock alone and says so; where a gate is declared, cannot be used and no lock is declared, nothing runs. A declaration of the gate that cannot be read is such a gate. A caller inside an admitted run (`CIDA_ADMIT_HELD`, its own or that of a process above it, naming a booking that still lives) never waits for the lock: it takes a free one and otherwise runs without, says so and claims no lock. A step that holds the lock waits for the gate at most half of the time it has left (never more than 2700 s) and then runs under the lock alone.
- The released program no longer holds the paths of the machine it was built on, and the same commit gives the same file on any machine.
- `float` asks the branch heads first and runs Cargo only for what moved; where nothing moved, it copies nothing and takes no Cargo lock. A committed lock that no longer fits its manifests (a dependency added and not locked) is no longer repaired silently while no head has moved: a `--locked` build then fails until the lock is updated.
- A newer moon no longer switches the reuse of results off: `cmnp` asks moon whether it keeps the contract instead of listing versions. A CI job says once, as a warning, why a cacheable check runs uncached.
- An output that `nix flake check` does not build is no longer reported as a skipped test.
- ccid's own tests refuse a `channel.json` that lists more `previous` releases than ccid reads, and name the ones it would ignore.
- Copies that are written to afterwards (declared outputs and receipts moved into the checkout, the copy a check runs in, the TypeScript state, Tor evidence, `retained get --into`) are no longer made by the kernel: the bytes go into a new file that is then renamed over the destination. On ZFS a copy that shared its blocks and was written again could fail with an input/output error. Those copies take the space of their content.
- A new check kind `ccmp`: a release build ships cargo binaries built by the `ccmp` library, one row of its target table per platform. It runs only inside a release build; a repository that declares none renders as before (see `docs/release.md`).

## 0.1.2 — 2026-12-23

- The jobs of a release fetch the whole history of the commit and every tag (the tags from the forge itself), and fail when they cannot; before, they had one commit, so a repository's check of its version against the history was passed over. Re-render to get it.
- The pipeline render accepts the channels `crates`, `npm` and `pypi` on a binary program that declares a package of that registry in `packages`, as the release tool does; without one it refuses in the release tool's words.
- A build that an earlier boot cut off is no longer reused. While a job holds a target directory it keeps the boot id in `.ccid/boot`; a later boot that finds it sets the directory's content aside, builds afresh and removes the old content after a successful run (Linux; see `docs/execution.md`).
- A runner no longer reuses a result made elsewhere unless the check says it may. Every verdict key now holds `CI`, `ACT`, `GITHUB_ACTIONS`, `FORGEJO_ACTIONS` and `GITEA_ACTIONS`, the executor's own cache is asked for something else on a runner, and on a runner a lane's verdict counts only for a check with the new field `cache_portable = true`. Before this, a test that read one of these variables could be taken as passed on a runner without ever having run there.
- A run in which a test was skipped is no longer kept as a reusable pass: tests report it in the file `CCID_SKIPS`, or ccid reads it from their output; recorded runs show what passing tests print. A run that cannot say (the file gone or not a plain file, a line over 64 KiB, output left open) is not kept either. A replay of such a run by the executor's cache is refused and the check runs. A caller that sets `CCID_SKIPS` to a file of its own is told there. See `docs/verdicts.md`.
- `CARGO_PROFILE_*` variables are part of a verdict's key, so a pass made with overflow checks or debug assertions switched off is not taken for the check without them. `verdict-skipped` lists the lines that say a test was skipped (the first 50).
- `VERDICT_EPOCH` is 3: every stored verdict misses once.
- `[[tools]]` in `.ci/ccid.toml` (name, version, url, sha256): `job-run` fetches a released program, verifies its digest and puts it on the job's `PATH`. See `docs/job-runtime.md`.
- `job-run` fetches a cargo workspace's locked dependencies before a job's checks, with its own limit (`CCID_FETCH_TIMEOUT`, default 600 s), and a fetch that reaches it says that it was a time limit and whether it waited for a lock; the fetch with a registry token has the same limit. A check ended by its time limit says that it was the time limit, what it wrote last and how long before; outside a terminal, a check's output passes through ccid for that.

## 0.1.1 — 2026-12-20

- `ccid capabilities` also prints `render-stamp` (on every platform): this ccid writes the render stamp and refuses to overwrite a newer render, so a fleet re-render can refuse a ccid that would render a repository down.
- The channel's `previous` list is read up to four entries (was three), so a bump can keep the oldest accepted release on the list while the fleet re-renders past it.
- `ccid render` refuses to overwrite files rendered by a newer ccid. Every generated file with comment syntax carries a `# ccid-render-stamp: <version> <rev or ->` line directly after its marker (the version is the released version of the ccid that rendered it: the crate version is bumped only at a release, so a build from an unreleased commit carries the last released version it descends from; the revision is informational only and never compared, and there is no commit time); JSON outputs carry none. The stamp line is ignored when bodies are compared, so it never drifts a fleet, and a file whose body is unchanged keeps its bytes. `render` refuses (exit 2, nothing written) only when a file it would replace carries a strictly higher version; `render --check` never fails on the stamp alone, adding the same refusal only when the stamped version is higher and the body differs, so equal bodies pass whatever the stamp. Obsolete files are covered too: a file this ccid does not render would be deleted as the extreme case of a differing body, so a strictly higher stamp on it (an obsolete check-shell included) refuses both `render` and `render --check` with the same sentence, while an equal, older or missing stamp keeps the drift-or-delete behaviour. A missing or malformed stamp is treated as oldest, never an error, and ccid releases carry no pre-release tag (the comparison is major.minor.patch). Rollout: a ccid without the guard (including the channel's current one) sees the stamp line as body drift, so no repository may be rendered with this version before the channel names it; and a pre-guard ccid that renders removes stamps silently, so the guard protects only once every cached ccid has it. See `docs/rendering.md`.
- A library's PyPI package now packs with the uv a runner provisions: the pack runs `uv build` with
  `--require-hashes` (the flag uv 0.12, the runtime's pin, and later versions read), and a packer that
  cannot be started because it is not on `PATH` fails naming the program and the `[runtime] tools`
  remedy instead of a bare "No such file or directory". See `docs/release.md`.
- The pack check packs a library's JSR package (`jsr = "<package directory>"`): it reads the package config there (`jsr.json` or `deno.json`/`deno.jsonc`), collects the files `deno publish` collects (the config's `publish.include`/`publish.exclude` over the top-level `exclude`, the `.gitignore` chain, the `.git`/`node_modules` skips, the vendor skip deno resolves (`vendor = true` only, and only the resolved directory), symlinks skipped with a warning, the force-included config and licence, with publish globs matched case-insensitively), and writes `<scope>-<name>-<version>.jsr.tar.gz` reproducibly (sorted entries, mtime from `SOURCE_DATE_EPOCH`, fixed uid/gid/mode, a fixed gzip header from `flate2` at its default compression), refusing a name that is not `@scope/name`, a version that differs from the release version, and a bare specifier an import map or `package.json` would resolve (which `deno publish` rewrites when it uploads). `ccid release convert` declares it in `packages` between npm and pypi, and a library that names `jsr` in `registries` without a pack `jsr` key is refused naming the key to add. See `docs/release.md`.
- `ccid release` preflight refuses a commit whose gating jobs (`[verdict] jobs`, else `verify`) are not all green in the newest finished run of the exact commit, and one with none at all (a commit CI never saw); a still-running newest run does not decide, an older finished one does, and a missing gating job refuses by name. `--first-release-without-ci` (on `preflight` and `build`) is the one override, for a program's first release whose Actions came on after the commit: it says plainly that the release went out without a finished gating run, and is refused once the program has an earlier published release. See `docs/release.md`.
- Every non-zero exit of `ccid job-run` names its reason on stderr: a job command that is not the folded portable-paths path now runs supervised instead of replacing the process, so its failure prints `ccid job-run: the command of job <job> exited with code <n>` (or the signal that killed it) after the command's own output, instead of ending the log silently; a job command that cannot be started is named once, not twice. The command runs in the supervisor's process group (a runner's group kill reaches it, as with the old `exec`) and is forwarded `SIGINT`/`SIGTERM`/`SIGHUP` by pid only; descendants of the job command no longer inherit the lock file descriptors. See `docs/job-runtime.md`.
- New subcommand `ccid capabilities`: the optional abilities of this ccid, one name per line (`runtime-run`, `runtime-provision`, `runtime-provisioned`, `runtime-toolchain` on unix), so a caller such as cidr's provisioned spool can refuse a ccid without the offline mode before it builds.
- `ccid runtime-provision --toolchain FILE` provides a release record's exact toolchain: a `rustup:<toolchain>` entry (an exact `X.Y.Z`, `nightly-YYYY-MM-DD` or `beta-YYYY-MM-DD` name; channel names are refused) installs that toolchain into the provision's Rust homes under the shared-first toolchain lock, and a `nix:<store path>` entry is realised with a garbage-collector root below `<dir>/toolchain/`; everything is recorded in `<dir>/toolchain.json`. A provisioned `runtime-run` then puts the nix entries' `bin` directories first on `PATH`, sets `RUSTUP_TOOLCHAIN` and the Rust homes for the rustup entries, installs nothing, and refuses naming a store path that is gone or a toolchain that is not installed. Without `--toolchain` nothing changes. See `docs/job-runtime.md`.
- New subcommand `ccid runtime-provision --repo DIR --into DIR` and the variable `CCID_RUNTIME_PROVISIONED`: a prep step provisions a repository's `[runtime]` (tools with garbage-collector roots, their store paths, the fleet data, a declared `[toolchain]`), and a later `runtime-run` on a host without the nix daemon uses only what is provisioned there, never running nix or installing anything, and refuses naming what is missing. See `docs/job-runtime.md`.
- New subcommand `ccid runtime-run --repo DIR -- <argv...>`: run one command with the repository's `[runtime]` provisioned exactly as `job-run` provisions it for a job (state, tools on `PATH`, fleet rules, toolchain lock, locks held until the command exits), exiting with the command's status; without `[runtime]` the command runs unchanged. The release flow wraps its build command this way, so a tool declared in `[runtime]` is provisioned for the release exactly as for verify. See `docs/job-runtime.md`.
- The rendered `release.yml` limits `preflight`, `upload` and `promote` to `github.ref == 'refs/heads/main'` (as `handoff` already was): a dispatch on another branch no longer starts the jobs that hold the job token's release write; `build` and the legs follow from `needs`.
- Release and delivery are jobs of the repository's pipeline, and no publishing credential is an Actions secret. A manifest with
  a `[publish]` table and a `.ci/release.toml` renders `.forgejo/workflows/release.yml` (or `release-<program>.yml`): `preflight`,
  `build`, `upload`, one leg per declared OS on its own label, `promote` (stage, seal, promote) and `handoff`; a `[deliver]`
  table and a `.ci/delivery.toml` render `.forgejo/workflows/deliver.yml`: `build` (the CI check), `deliver-<target>` and `rollback-<target>`.
  Everything up to the built, recorded release uses the job token alone; the last job only writes a request file and starts a HOST
  UNIT (`<unit>@<instance>.service`, `unit` is a parameter: default `release-publish` and `delivery`) that holds the keys and `start` is the command that starts it (default `systemctl`); the host side is a pair of units (a
  build unit without a credential that verifies the commit and builds; a unit with the keys that checks again, never runs repository code,
  and publishes or delivers), and a build the workflow runs is a CI check, never the source of what goes out. `[deliver] destination` is
  `unit` by default (the host units' own build); `release` (a `release` job puts the bundle into a forge release with the job token, the
  weaker route for a deployment with no host unit) is refused at render time until the release tool this ccid renders for (cidr dfc5207, `CIDR_FLAGS`) has
  `cidr worker publish --to-release`, and `package` is refused because a job token cannot write generic packages here; a spelling variant
  (case, whitespace) meets the same refusal. The release tool's commands AND flags a rendered workflow calls are checked against one
  declared table (`CIDR_FLAGS`, the flags of cidr dfc5207), which also turns a destination on. The unit checks the gates again and publishes every channel the release table declares. The keys earlier drafts took (`secret`, `permit_repo`,
  `fetch_keys`, `read_secret`, every `*_secret`) are refused naming that route; so is any workflow that maps a secret named like a
  registry, provider or signing credential (`render` and `render --check`; a name rule, defence in depth: the boundary is the host unit, whose request is an untrusted claim,
  `docs/pipeline.md`). The release `handoff` runs on main only. Channels (`crate`, `npm`, `pypi` kinds, `channels`,
  `[program.homebrew]`, `[program.scoop]`) are declared, validated and listed in the workflow header; an Intel macOS platform is
  refused; JSR is accepted in `[release] registries` (it was refused). New subcommand `ccid step-run`, the `job-run` preparation of
  `fetch_keys` for one command; `tools.<name>` channel members for our tools; the source step falls back to the forge when the
  runner's local copy lacks the commit. Every step of the pipeline workflows has a role (`code`, `fetch`, `holder`, `handoff`) that
  `render --check` enforces: no credential in a step that runs repository code, none at job level, no checkout in a delivery job.
  `.ci/release.toml` and `.ci/delivery.toml` are data files of the `render_schema = 3` surface. See `docs/pipeline.md`.
- A workflow whose jobs all declare `paths` filters its `pull_request` trigger by the same list as its `push` (a docs-only pull
  request used to start every workflow). A workflow that holds a gating job (`[verdict] jobs`, else `verify`) is never filtered on
  pull requests: its verdict is the check a proposal needs to land, and a required check that does not start blocks the proposal.
- Compile-cache metrics: when the runner names a directory in `CCID_KACHE_METRICS_DIR`, ccid reads kache's `events.jsonl` from the
  job's scratch just before dropping it and writes one small JSON file there (checks, repository, commit, event counts by `result`,
  bytes), renamed into place; nothing is written and nothing fails without events. See `docs/kache-metrics.md`.
- `ccid render` and `render --check` refuse a CACHED check that needs the ssh fetch of a job that declares `fetch_keys` (a cached
  check runs with only its declared environment and never gets `GIT_SSH_COMMAND`), naming the check and the ways out
  (`cache = false`, or `GIT_SSH_COMMAND` in `cache_env`), instead of failing at run time with "Host key verification failed".
  See `docs/rendering.md` for what is and is not detected.
- Private dependencies without a secret where the forge allows it, from tests on the forge itself: `fetch_job_tokens = ["registry"]`
  reads a private cargo registry of the job's own organisation with the job token, and `fetch_rewrites = [[https prefix, ssh
  prefix]]` (with `fetch_keys`) fetches a private git dependency over ssh in the dependency fetch only (the job token cannot read
  another repository). Both use the fetch-first, offline-after path of `fetch_tokens`. Cargo's built-in `cargo:token` provider no
  longer stops the fetch.
- Forgejo jobs can read private crates from the forge's cargo registry with `fetch_tokens = ["example-crates"]` (cargo registry
  names). The renderer maps the Actions secret `CARGO_REGISTRIES_<NAME>_TOKEN` into the `job-run` step as
  `CCID_FETCH_TOKEN_<NAME>`; `job-run` runs `cargo fetch --locked` with `CARGO_REGISTRIES_<NAME>_TOKEN` in that process
  alone, then runs the job command offline (`CARGO_NET_OFFLINE=true`) without any of them. It refuses a missing secret and a
  checkout whose cargo configuration names a credential provider or process. `fetch_tokens` needs `render_schema` 2 or 3.
- Crow is retired from ccid. Removed: the `crow-ci` subcommand and the `ci-job`
  subcommand with the whole `submission` module behind them (the Crow API client,
  `submission.json` and `--submission-config`), the `adapters/crow.yaml` validation
  file and the `.crow/` workflows, the Crow push-adapter and push-consumer
  templates, and the `[render]` keys `allow_crow`, `tool_secret_binary`,
  `tool_secret_binary_sha256` and `resolver_token_secret`. `ci-job` located the
  pinned tool in the rendered Crow workflows, which ccid no longer writes.
  A job with `scheduler = "crow"` is refused outright ("Crow is retired: set
  scheduler = \"forgejo\""), as are `push_branches` on a non-Forgejo job and
  `[push_consumer]`; jobs that carry `secrets` are refused too, since only Crow
  projected them. `scheduler` now defaults to `forgejo` (it was `crow`).
  `ccid render` still removes generated Crow adapters that earlier renders wrote
  and leaves hand-written ones alone; `ccid surface plan` still drops a retired
  `allow_crow` key when it moves a manifest to `render_schema = 3`.
  `adapters/registry_publish.py` verifies a preparation receipt's tool revision
  against `[render].tool_revision` in `.ci/ccid.toml` (a repository with no
  `render_schema`); a source with no manifest, or one on `render_schema` 2 or 3
  (which pins no tool), fails with a message. Receipts prepared under Crow that
  carry only a Crow `ccid.yaml` can no longer be verified. A malformed
  `.ci/archives.toml` or `.ci/live-inputs.toml` no longer fails `ccid render`
  (the Crow adapters read them); the Tor jobs still read them.
- Forgejo jobs can declare read-only ssh fetch keys with a job-level
  `fetch_keys = ["READ_KEY"]` and a top-level `known_hosts = ["[git.example.test]:2222 ssh-rsa ..."]`
  list. Each name is an Actions secret holding the base64 of an OpenSSH
  read-only deploy key; `ccid job-run` decodes it into a 0600 file in a 0700
  directory under the job's temp directory, writes `known_hosts` beside it,
  sets `GIT_SSH_COMMAND` with `IdentitiesOnly=yes` and
  `StrictHostKeyChecking=yes`, removes the `CCID_FETCH_KEY_*` variables from
  the command environment, and fails naming a missing or empty secret before
  the command runs. Host keys are never accepted on first use. `fetch_keys` is
  refused on Crow, remote and other non-Forgejo jobs, and `secrets` remains
  refused on Forgejo jobs. The decoded key file remains readable by the job's
  own commands; that is the accepted cost. Cargo needs
  `net.git-fetch-with-cli = true` so Git uses `GIT_SSH_COMMAND`.
- `ccid job-run` prepares a job's `fetch_keys` once, before the submodule
  checkout, and runs `git submodule update` with that `GIT_SSH_COMMAND` as
  well as the job command: a private submodule in another repository is
  declared with its ssh URL and fetched with the deploy key, with the same
  `known_hosts` and `StrictHostKeyChecking=yes`. The job token header stays
  for https submodule URLs, the command reuses the same key files, and jobs
  without `fetch_keys` are unchanged.
- Render adds `CCID_FETCH_KEY_<NAME>: ${{ secrets.<NAME> }}` to the
  `ccid job-run` step of a job that declares `fetch_keys`; jobs without
  `fetch_keys` render byte-for-byte as before.
