# The job runtime (`[runtime]`)

A Forgejo job whose command is `ccid:run-declared-checks` runs `ccid check` over the job's checks.
Before `[runtime]`, a repository that needed persistent CI state, tools from a nixpkgs pin and the
shared toolchain lock gave its jobs a script instead (`.ci/run-cached.sh`, with
`.ci/toolchain-lock.sh`). Every such script is a variant of one skeleton. With
`[runtime]` declared, `ccid job-run` does what the skeleton did, and the script goes.

```toml
[jobs.verify]
scheduler = "forgejo"
runs_on = "linux"
checks = ["verify", "advisories"]
workflow = "ci"
command = ["ccid:run-declared-checks"]

[checks.advisories]
kind = "commands"
commands = [["cargo", "deny", "--locked", "check", "advisories"]]
cache_pure = false              # advisories change without the tree changing

[runtime]
tools = ["python3", "cargo-deny", "cargo-llvm-cov"]   # nixpkgs attribute paths
install_root = false            # true: CARGO_INSTALL_ROOT = <state>/install-bin, its bin on PATH
state_env = { YARN_CACHE_FOLDER = "yarn-cache" }      # further persistent directories, by variable

[toolchain]                     # only with [runtime]
nightly = true                  # nightly with llvm-tools (coverage)
targets = ["stable:wasm32-unknown-unknown"]
```

The table names are working names.

## Released tools

A job that needs a released program, not a package of the pin, names it at the top of `.ci/ccid.toml`:

```toml
[[tools]]
name = "yardcheck"
version = "1.2.3"
url = "https://downloads.example/yardcheck-1.2.3-x86_64-linux"
sha256 = "<64 hex digits>"
```

`job-run` fetches the file (with `curl`, without any token, so the address has to be readable anonymously), runs it only
when its sha256 is the declared one and puts it on the job's `PATH` under `name`. It is the program itself, not an
archive, and one file is for one platform. Nothing is built. Fetched files are kept by digest under `CCID_TOOL_ROOT`
where the job may write there (else in the user's cache), and each job gets its own verified copy. `ccid check` on a workstation fetches nothing. An
older ccid refuses the key, so a repository declares it only once the ccid its runners use knows it.

## Exact-version tools

`tools` entries are attributes of the one nixpkgs pin the runtime and the check-shell share (`NIXPKGS_REVISION` in
`crates/ccidb/src/runtime.rs`, equal to the pin of `crates/ccidmain/src/render/check-shell.nix`). Whatever that pin carries can be declared today, so a job
that needs a script interpreter, a JavaScript runtime and a headless browser declares them:

```toml
[runtime]
tools = ["python3", "nodejs_24", "chromium", "chromedriver"]   # at the current pin: 3.14, 24.18, 151, 151
```

A tool whose version must equal something the repository pins elsewhere is declarable only as far as the pin has that
version. `wasm-bindgen-cli` is the case at hand: the `wasm-bindgen` CLI must be exactly the version of the `wasm-bindgen`
crate in the repository's `Cargo.lock`. The current pin has `wasm-bindgen-cli` 0.2.121 and the versioned attributes
`wasm-bindgen-cli_0_2_93` to `wasm-bindgen-cli_0_2_126` (a newer nixpkgs revision carries up to `_0_2_127`); it has no
`wasm-bindgen-cli_0_2_130`. A job that needs 0.2.130 therefore needs one of:

| Way | What changes | Cost |
|---|---|---|
| a newer nixpkgs pin that has `wasm-bindgen-cli_0_2_130` | `NIXPKGS_REVISION` and `NIXPKGS_NAR_HASH` of the runtime and the check-shell, with a declared template transition for the check-shell | every repository's shell and tools move with it: one reviewed fleet bump |
| an exact-version tool built from its source hash | a `[runtime]` key for nixpkgs' `buildWasmBindgenCli` (version, source hash, cargo hash) | one derivation per version, built once on the build host and kept in the binary cache; the job only substitutes it |

The second way, as a `[runtime]` key (described, not built; no pin is bumped by it):

```toml
[runtime.wasm_bindgen]            # an exact-version tool, built from its source by nixpkgs' own builder
version    = "0.2.130"            # must equal the wasm-bindgen crate of Cargo.lock
src_hash   = "sha256-..."         # the hash of the crate source (what `fetchCrate` verifies)
cargo_hash = "sha256-..."         # the hash of its vendored dependencies (what `fetchCargoVendor` verifies)
```

The runtime would build `buildWasmBindgenCli { src = fetchCrate { pname = "wasm-bindgen-cli"; inherit version; hash = src_hash; };
cargoDeps = rustPlatform.fetchCargoVendor { inherit src; inherit (src) pname version; hash = cargo_hash; }; }` at the SAME nixpkgs
pin (the builder exists there), put its `bin` on `PATH` like a `tools` entry, and fail the job when the declared version is not the
`wasm-bindgen` version of `Cargo.lock` (so the CLI and the crate cannot drift). The two hashes are the only new data; a build on
the build host fills the binary cache, so a runner substitutes it. The key needs a parser, the nix expression, the lock check and
tests, and a decision that exact-version tools belong in the manifest, which is why it is not a change to `tools`.

Neither is a small extension of `tools`; until one is chosen a repository that needs an exact version the pin lacks keeps the
check that needs it manual.

## FreeBSD builds (opt-in, build only)

`targets = ["stable:x86_64-unknown-freebsd"]` in `[toolchain]` makes the job cross-compile for FreeBSD on the linux
runner: rustup adds the standard library, the runtime adds the nixpkgs cross compiler
`pkgsCross.x86_64-freebsd.stdenv.cc` (clang over the FreeBSD 15 sysroot, substituted from the binary cache, no network)
and exports `CC_x86_64_unknown_freebsd`, `AR_x86_64_unknown_freebsd` and
`CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_LINKER`, so C dependencies built by the `cc` crate (ring, aws-lc-sys) link.
There is no FreeBSD kernel here: the check compiles and links, it never tests. Declare it as a plain check and name
the job so, and pass the three variables through `cache_env`, which also keys the sysroot (the value is the compiler's store path, which fixes it):

```toml
[checks.freebsd-build]
kind = "commands"
commands = [["cargo", "build", "--locked", "--target", "x86_64-unknown-freebsd"]]
cache_env = ["CC_x86_64_unknown_freebsd", "AR_x86_64_unknown_freebsd", "CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_LINKER"]

[jobs.freebsd-build-only]       # build only: no tests run on FreeBSD
scheduler = "forgejo"
runs_on = "linux"
checks = ["freebsd-build"]
workflow = "ci"
command = ["ccid:run-declared-checks"]
```

## What `job-run` does with `[runtime]`

After the source is staged and `render --check` passed, before the job command starts:

1. **State.** The root is `CI_CACHE_ROOT`, else `CARGO_HOME`; it must be absolute. The repository's
   state is `<root>/ccid-cached/<namespace>`, where the namespace is the first 24 hex characters of
   `sha256(CI_REPOSITORY_URL)`. Toolchains are shared: `CI_TOOLCHAIN_ROOT` (absolute), else
   `<root>/ccid-cached/toolchains`. These are the script's paths, so the state of a repository that
   moves from the script to the runtime carries over.
2. **State lock.** `<state>/lock`, shared, for the whole job: jobs of the repository run together
   (see "Concurrent jobs of one repository"). The scripts' `flock 9` takes it exclusive, so a job of
   the same repository that still runs a script excludes them and waits for them; a job that does not
   get it within `CI_TIMEOUT` seconds (default 2700) ends with exit 1.
3. **Tools.** `nix build --no-link --print-out-paths` of moon, proto and every `tools` entry at the
   nixpkgs revision and NAR hash of the rendered check-shell (`crates/ccidmain/src/render/check-shell.nix`; a test keeps
   the two pins equal). Each output's `bin` goes in front of `PATH`, the last one first. moon and
   proto are always built: `ccid cached` runs checks through moon, and the toolchain lock provisions
   Rust through proto. A failed build stops the job (exit 2).
4. **Environment.** `PROTO_HOME=<toolchains>/proto`, `MOON_HOME=<state>/moon-home`,
   `PROTO_AUTO_CLEAN=false`, `PROTO_TELEMETRY=false`, `PROTO_YES=true`, and `PATH` =
   `<this ccid's directory>:<proto>/shims:<proto>/bin:<tools>:<PATH>`. With `[toolchain]` also
   `RUSTUP_INIT_SKIP_PATH_CHECK=yes`, `RUSTUP_TOOLCHAIN=stable`, `CI_JOBS` (default 2),
   `CARGO_BUILD_JOBS=$CI_JOBS`, `RUST_TEST_THREADS=${CI_TEST_THREADS:-2}` and
   `CARGO_NET_GIT_FETCH_WITH_CLI=true`. `ccid check` derives the parallelism of what it runs from
   `CI_JOBS` itself (see `execution.md`).
5. **Git aliases.** Every legacy owner prefix of the release channel's fleet data
   (`Fleet::insteadof_pairs`) becomes a `url.<canonical>.insteadOf` rule, appended as
   `GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` after the `GIT_CONFIG_COUNT` entries the environment
   already has. Without fleet data the job refuses to start (exit 2): it would otherwise fetch first-party
   dependencies through the legacy URLs.
6. **Toolchain** (`[toolchain]`). The shared-first toolchain lock of `ccid toolchain ensure`
   (`<toolchains>/install.lock`, same protocol and lock file as `toolchain-lock.sh`) with the job's
   environment and the Rust homes `ccid check` uses (`CCID_RUSTUP_HOME`, `CCID_CARGO_HOME`). Then
   `rustup which --toolchain stable cargo` and its directory in front of `PATH`. A toolchain that cannot be
   provisioned in time ends the job with exit 1.
7. **Directories.** `install_root`: `CARGO_INSTALL_ROOT=<state>/install-bin`, its `bin` on `PATH`.
   `ARTIFACT_ROOT`: the runner's (absolute), else `<state>/release-artifacts`. Each `state_env`
   variable: `<state>/<directory>`. All are created.
8. **`SOURCE_SHA256`.** In a git checkout, the sha256 of `git archive --format=tar HEAD`, the value
   the scripts exported for their receipts. A plain source export gets none.
9. **The command.** `ccid check --repo . --check <each declared check>`, inside the rendered
   check-shell when the repository has one, with the job's stderr joined to its stdout (the scripts'
   `exec 2>&1`). The command runs in the supervisor's process group, not its own: a runner that
   cancels a job step kills the step's process group, and the command must die with that kill —
   as it did when `job-run` `exec`'d it — rather than survive as an orphan after `job-run` is
   gone and its (close-on-exec) lock descriptors are closed. `job-run` stays as the command's
   supervisor, forwards `SIGINT`/`SIGTERM`/`SIGHUP` to the command's pid only (and `SIGKILL`
   after the 10 s grace), and does not itself exit on those signals before the command is gone:
   both locks stay held by `job-run` until the command exits, exactly as with the script, and a
   non-zero exit is named on stderr (`ccid job-run: the command of job <job> exited with code <n>`)
   instead of ending the log silently.

## One command outside a job: `ccid runtime-run`

A command run outside a job (a release's build command, run by the release tool in the checkout)
needs the same tools, state and locks a declared check sees, without re-declaring them in its own
script:

```sh
ccid runtime-run --repo . -- <argv...>
```

It reads the repository's `.ci/ccid.toml`; when the manifest declares `[runtime]` (and `[toolchain]`
as `job-run` treats it), it prepares the runtime exactly as `job-run` does (step 1-8 above: state
under `CI_CACHE_ROOT`/`CARGO_HOME`, the state lock, the tools on `PATH`, the fleet `insteadOf`
rules and the toolchain lock), runs the command with that environment added and the locks held
until the command exits, and exits with the command's status (a death by signal is `128 + signal`).
Errors name what is missing: fleet data (from `CCID_FLEET_FILE`, `CCID_CHANNEL_FILE` /
`CIDR_CHANNEL_FILE`, or the shim's `last-good.json`, as for `job-run`), the repository URL
(`CI_REPOSITORY_URL`, else the checkout's `origin` remote), and the state root
(`CI_CACHE_ROOT`/`CARGO_HOME`). Without `[runtime]` the command runs unchanged. Either way the command
gets exactly the caller's environment (plus the runtime's) and a closed stdin, so wrapping a command
changes nothing but its tools. `runtime-run` exists on unix hosts only, as the runtime does.

The release flow wraps its build (and a leg's) command this way when the repository declares a
`[runtime]` table, the same condition `job-run` provisions on, and the host is unix, so a declared
tool is provisioned for the release exactly as for verify and is never re-declared in a release
script. The channel's ccid must carry `runtime-run` before a channel release tool that wraps does.

## A host without the nix daemon: `ccid runtime-provision` and `CCID_RUNTIME_PROVISIONED`

A host that must not reach the nix daemon (the release publish host's build unit runs repository code with no
credential and no daemon) runs `runtime-run` on a runtime an earlier step provisioned:

```sh
ccid runtime-provision --repo <checkout> --into <dir> [--toolchain FILE]   # the prep step: may use nix, the daemon and the network
CCID_RUNTIME_PROVISIONED=<dir> ccid runtime-run --repo . -- <argv...>   # the build: no nix, nothing installed
```

`runtime-provision` builds the repository's `[runtime]` tools (moon, proto and the declared ones, at the
check-shell's pin) with garbage-collector roots below `<dir>/tools/<key>/`, records the pin, the attributes and the
store paths in `<dir>/tools/<key>.json` (`<key>` hashes the pin and the attributes), copies the fleet data it was
given (`CCID_FLEET_FILE`, `CCID_CHANNEL_FILE` / `CIDR_CHANNEL_FILE`, or the shim's channel) to `<dir>/fleet.json`, and
installs a declared `[toolchain]` into its environment's Rust homes under the shared-first toolchain lock. It refuses
to run with `CCID_RUNTIME_PROVISIONED` set.

With `--toolchain FILE` it also provides a release record's exact toolchain. FILE is either a release record
(it uses `.toolchain.provision`) or the provision object itself (tool -> source). Each entry is provided:

- `rustup:<toolchain>`: that exact toolchain is installed into the provision's Rust homes (the canonical
  `CCID_RUSTUP_HOME` / `CCID_CARGO_HOME`, else `RUSTUP_HOME` / `CARGO_HOME`) under the shared-first toolchain
  lock, with a minimal profile plus the cargo and rustc components. The name must be exact — `X.Y.Z`,
  `nightly-YYYY-MM-DD` or `beta-YYYY-MM-DD`; a channel name such as `stable` is refused by name, since it
  does not pin a build. One toolchain for several tools (cargo and rustc record the same name) is installed once.
- `nix:<store path>`: the path is realised with `nix-store --realise` (as the `[runtime]` tools are built)
  and left a garbage-collector root below `<dir>/toolchain/`. A path outside the store directory
  (`NIX_STORE_DIR`, else `/nix/store`) is refused by name.
- any other source form is refused, naming the tool.

Everything provided is recorded in `<dir>/toolchain.json` (tool -> source, plus for rustup the toolchain's
directory, `<RUSTUP_HOME>/toolchains/<toolchain>`).

With `CCID_RUNTIME_PROVISIONED=<dir>` the runtime never runs nix and installs nothing: it reads the tool set's record,
checks that each recorded path is an entry of the nix store (`NIX_STORE_DIR`, else `/nix/store`; any other
directory is refused by name, since the record is written by a more privileged step for an isolated build) and is still there, takes the fleet data from `<dir>/fleet.json` when `CCID_FLEET_FILE` is not
set, and accepts a `[toolchain]` only when it is already installed. Anything missing is refused with exit 1, naming
it (the tool set and the record file with the prep command, a store path that is gone, a toolchain that is not
installed). State, locks and scratch are as without it: `CI_CACHE_ROOT` (or `CARGO_HOME`) must be writable.

When `<dir>/toolchain.json` is there, a provisioned `runtime-run` hands the command exactly those tools:
the nix entries' `bin` directories come first on `PATH` (before the `[runtime]` tools), and the rustup
entry sets `RUSTUP_TOOLCHAIN` to the exact toolchain with the provision's Rust homes (`RUSTUP_HOME` /
`CARGO_HOME`, from the canonical `CCID_RUSTUP_HOME` / `CCID_CARGO_HOME` when the caller names them), its
toolchain `bin` on `PATH` ahead of the `[runtime]` tools. Nothing is installed; a recorded store path that
is gone, or a toolchain whose directory is gone, refuses with exit 1 naming it. Without `toolchain.json`
nothing changes. A declared `[toolchain]` still takes its lock in provisioned mode (which installs nothing),
and the exact toolchain above wins over its `stable` default for `RUSTUP_TOOLCHAIN`.

`ccid capabilities` prints `runtime-run`, `runtime-provision`, `runtime-provisioned` and
`runtime-toolchain`, one per line (on unix; nothing elsewhere), then `render-stamp` on every platform (see
`docs/rendering.md`). A caller that relies on this mode asks first
and refuses a ccid that lacks the line: cidr's provisioned spool (`CIDR_SPOOL_RUNTIME=provisioned`) refuses
before it builds, and a caller that provisions an exact toolchain refuses a ccid without `runtime-toolchain`.

## Concurrent jobs of one repository

The scripts held `<state>/lock` exclusive for the whole job, so the jobs of one repository ran one at
a time on a runner, and every further job waited inside a runner slot for up to `CI_TIMEOUT`. The
reasons were the script's: it linked the checkout's `.moon/cache` into `<state>/moon-cache` (moon has
no in-flight merging, two runs of one task both write), rebuilt directories in the state without a
lock of their own (a venv removed and recreated, `cargo install`), and its toolchain lock was
exclusive at first. None of them holds for the runtime: it makes no moon cache link (the result cache
is `ccid cached`'s, `CCID_RESULT_CACHE`, with a lock per content key), the toolchain lock is
shared-first, and the job writes into the state only through tools that lock what they write. The
state lock is therefore shared. What concurrent jobs of one repository use, and how:

| Place | Shared by concurrent jobs | Protected by |
|---|---|---|
| checkout | no: one source slot per job (`CCID_SOURCE_ROOT/<repo>/<job>/slot-N`) | the slot claim; a freshly claimed slot is owned by the claiming process alone, so git lock files a killed run left (`shallow.lock`, `index.lock`) are removed right after the claim, each removal reported on stderr; a lock that a running process still has open (`/proc/<pid>/fd`, `lsof` where there is no /proc) is left in place and said so, and so is one whose holder the host cannot tell |
| `.moon/cache`, `.ccid/executor.lock` | no: in the checkout | cmnp's workspace lock |
| result cache (`CCID_RESULT_CACHE`) | yes, by every repository | a lock per content key: one job computes, the others wait and hydrate |
| Cargo target directory (derived) | no: one instance per running check (`execution.md`) | the instance's `.ccid/lock` |
| `moon-home/` | yes | moon's own plugin handling, as in the shared `PROTO_HOME` |
| `install-bin/` | yes | `cargo install`'s lock on the install root |
| `release-artifacts/` | yes (data: consumers pin captures by digest) | writers write per commit through a rename (`resolve-lock`, coverage reports) |
| `state_env` directories | yes | the tool: it must allow concurrent use (npm, pip, uv, cargo do; yarn classic needs `--mutex`) |
| toolchains (`proto/`, `install.lock`) | yes, by every repository | the shared-first toolchain lock |

The paths do not depend on the job, so concurrent jobs compute the same result keys (an install root
in the environment of a `commands` check is part of its key): the result cache runs a check once for
all of them. A job therefore still waits for another job when both compute the same check on the same
content (then it hydrates the result), for a job script of the same repository (above), for a source
slot of the same job (`CCID_SOURCE_SLOTS`), for an explicit `CARGO_TARGET_DIR` another check holds,
and for the shared toolchain lock while a missing toolchain piece is provisioned. Every one of these
waits happens inside the job, so inside a runner slot.

Not made safe by the shared lock: a repository script that writes into the state or
`$ARTIFACT_ROOT` in place (a `cp` or `rm -rf` and rebuild of a fixed path) can now meet the same
script in a concurrent job; such a script takes its own lock (`flock` on a file beside what it writes)
or writes through a temporary path and a rename.

## What the runtime does not do

- It creates nothing in the checkout. In particular it never makes `.moon/cache/hashes` or
  `.moon/cache/outputs`: `ccid cached` links those into the result cache itself, and a directory or link
  made by anyone else makes the cached executor refuse its cache ("Moon artifact cache belongs to a
  different coordinator"), so the checks run uncached and no verdict is recorded. The scripts that
  linked them into `<state>/moon-cache` lost the result cache that way.
- It never resolves or moves dependencies and runs no `cargo update` (the owned-crate float runs
  inside `ccid check`, outside the checkout).
- It prints no tool versions and guards no check selection: a check keys its tools through
  `cache_tools` and fails without them, and the job's declared checks are the selection.
- It installs nothing besides the toolchain protocol's own guarded installs.

## Rules

- `[runtime]` serves `ccid:run-declared-checks` jobs only: a Forgejo job with its own command in a
  manifest with `[runtime]` is refused when the manifest is planned or rendered.
- `[toolchain]` without `[runtime]` is refused (nothing else reads it).
- `tools` are nixpkgs attribute paths (`[A-Za-z0-9_+-]` segments joined by `.`), each once, without
  moon and proto.
- `state_env` names an uppercase variable that neither the runtime nor the runner owns, and one plain
  directory name that the runtime does not use itself (`lock`, `moon-home`, `install-bin`, ...).
- Both tables are new keys: an older ccid refuses a manifest that has them (`deny_unknown_fields`), so a
  repository uses them only after the release that knows them is on the channel and in its land gates.

## Moving a repository

1. In `.ci/ccid.toml`: every job's `command` becomes `["ccid:run-declared-checks"]`; `[runtime]`
   gets the script's `nix build` attributes without moon and proto, `install_root = true` if the
   script set `CARGO_INSTALL_ROOT`, and its `$state`-relative exports as `state_env`; `[toolchain]` gets
   `TOOLCHAIN_WANT_NIGHTLY` and `TOOLCHAIN_WASM_TARGETS`; a check the script ran with `ccid check`
   instead of `ccid cached` (advisories, registry reads) gets `cache_pure = false`; static exports of the
   script become the job's `environment`; a pre-check line (`nix flake metadata --no-update-lock-file`)
   becomes a declared check.
2. Delete `.ci/run-cached.sh` and `.ci/toolchain-lock.sh`; `ccid render`.
3. The commit's own verify run is the proof.

Blocks the runtime does not cover stay in the repository's script until they are ported: tools found
by path (`CHROME_BIN=$(command -v chromium)`), interpreter environments built from a nix expression,
a second nixpkgs pin, exit traps that copy reports, services started for a test (valkey, PostgreSQL),
per-tool proto homes and fixture clones.

## Replacing a hand-written `.ci/run-cached.sh`

`ccid` renders no `pip`, `google-chrome` or `cargo llvm-cov` probe: those lines live in a repository's own
hand-written `.ci/run-cached.sh`, which `ccid job-run` with `[runtime]` replaces (surface class `job-script`).
Nothing is provisioned for a repository that does not declare it. A Rust repository with browser or wasm
tests and coverage declares its tools instead, from the same nixpkgs pin:

```toml
[runtime]
tools = ["chromium", "chromedriver", "cargo-llvm-cov", "wasm-pack"]
```

`chromium` is free software and is what `wasm-bindgen-test-runner` drives with `CHROME_BIN`; use
`google-chrome` (unfree, not in the pin) only when a test needs Chrome itself. A Python tool such as
`python3 -m pip` has no place in a Rust repository's CI: delete the probe with the script.
