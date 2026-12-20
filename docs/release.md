# The release flow (`render_schema = 3`, `[release]`)

A repository that declares `[release]` gets one workflow, `.forgejo/workflows/release.yml`, and the
command `ccid release`. The flow is the same for every repository: the version comes from the
repository's own version file, the platform set follows from the version, one draft collects every
file, and a green run publishes it. There are no knobs besides the table below.

A repository that declares its releases in `.ci/release.toml` instead (`[publish]`) gets the same shape of workflow driving the
release tool, with the secret-isolation rule enforced by `render --check`: see [pipeline.md](pipeline.md). The two do not mix.

```toml
[release]
kind = "binary"                      # binary | library
version = "Cargo.toml"               # Cargo.toml, package.json or pyproject.toml (a path inside the repository)
platforms = ["linux-x86_64", "linux-aarch64", "macos-x86_64", "macos-arm64", "windows-x86_64", "windows-arm64"]
build = ["release-build"]            # checks the release job runs; they leave the release's files in $CCID_RELEASE_DIR
legs = { windows = "release-windows", macos = "release-macos" }   # the check each leg runs on its label
seal = ["release-seal"]              # checks promotion runs on the complete draft to derive the manifests
manifests = ["manifest.json"]        # the only files promotion may replace (besides SHA256SUMS)
scratch = ["macos-tests-*"]           # draft-only: deleted by promotion before the seal, never in SHA256SUMS
registries = ["crates"]              # crates | npm | pypi | aur | jsr
notes = "CHANGELOG.md"               # optional: the text of the release (default: one generated line)
```

`seal` and `manifests` go together (or neither). A library (`kind = "library"`) has no `platforms`, no
`legs`; its release is the registry packages the build checks leave in `$CCID_RELEASE_DIR`.

The jobs are not declared: `[jobs.release]`, `release-windows`, `release-macos`, `release-promote` and
the workflow name `release` belong to the table (a declared job with one of those names is refused).

## Several products in one repository (`[release.<product>]`)

A repository that releases more than one thing (a monorepo: CLI, TUI, desktop) declares one table per product instead of
`[release]`. A table with a `kind` key is the single form; otherwise every key is a product name (lowercase letters and
digits, starting with a letter; not `promote`, `windows` or `macos`):

```toml
[release.cli]
kind = "binary"
version = "careervector-cli/Cargo.toml"     # each product reads its own version file
supported = ["linux-x64", "linux-arm64", "macos-x64", "macos-arm64", "windows-x64", "windows-arm64"]
build = ["cli-release-build"]
legs = { windows = "cli-release-windows", macos = "cli-release-macos" }
```

Everything the single form names is named after the product: the jobs `release-<product>`, `release-<product>-windows`,
`release-<product>-macos`, `release-<product>-promote`, the workflow `.forgejo/workflows/release-<product>.yml`, the draft
`build-<product>-<commit>` and the public tag `<product>-v<version>`. A job of a product sets `CCID_RELEASE_PRODUCT`, so the
scripts of a leg (`$CCID_BIN release fetch ...`) work on their own product's draft. Releases of two products at one
commit do not meet.

## Release levels (`supported`)

`platforms` (above) keeps the older rule: a patch holds `linux-x86_64`, every other version all platforms. A product that
declares `supported` instead lists every platform it can build, in the ids of the release-platforms catalog
(`linux-x64`, `macos-arm64`, `windows-x64`, ...), and the catalog decides which of them a release builds: a platform's tier
(`vip`, `major`, `minor`; the highest tier that lists it, an unlisted platform is `minor`) is built for the release levels the
tier names. With the owner's catalog a patch builds `vip`, a minor `vip` and `major`, a major every supported platform. The
catalog is the `release_platforms` member of the release channel (`channel.json`, generated from the infrastructure's
`catalog/release-platforms.toml`, never edited by hand; schema in `crates/ccidmain/src/release/tiers.rs`), or, for a local run, the file
`CCID_RELEASE_PLATFORMS_FILE` names; ccid maps the catalog's ids to its own platform vocabulary in one place (`tiers::to_ccid`). A
product with `supported` and no catalog is refused, never guessed. `platforms` and `supported` are not both declared.

## What a version releases

| version | class | platforms |
|---|---|---|
| `X.Y.Z`, `Z > 0` | patch | `linux-x86_64` alone |
| `X.Y.0`, `Y > 0` | minor | every platform in `platforms` |
| `X.0.0` | major | every platform in `platforms` |

A suffix (`-rc.1`, `+build`), a leading zero, two numbers and `0.0.0` name no release and are refused.
`ccid release version` prints `0.1.0 minor`; `ccid release platforms` prints the set.

## The run

```text
dispatch release on main
  release (linux)          preflight, the build checks, ONE draft build-<commit>
  release-windows (windows) only if the version holds a Windows platform
  release-macos (macos)     only if it holds a macOS platform; after the Windows leg when both exist
  release-promote (linux)   after every leg that ran: seal, SHA256SUMS, the draft becomes v<version>
```

The jobs are ordered by `needs`; the release job tells the legs whether they run (its outputs `legs` and
`released`, written to `$GITHUB_OUTPUT`). A failed leg stops the promotion. Nothing polls and nothing is
dispatched by a finishing step. A newer dispatch waits for the run that
holds the draft (`cancel-in-progress: false`).

**`ccid release build`** (the release job)

1. Preflight: the source is the tip of `main`; neither a release nor a tag `v<version>` exists (a version
   is released once); the commit's `ccid/verdict` status is not red (an absent one is noted, not refused);
   and every gating job (each of `[verdict] jobs`, else `verify`) is green in the newest *finished*
   run of the exact commit being released, in the workflow that job declares — a run that is still
   waiting or running does not decide, an older finished one does. With no finished run CI never saw
   the commit and the release is refused; a red or missing gating job in that run refuses the same
   way, naming the job. The one exception is a program's first release whose Actions came on after
   the commit: `--first-release-without-ci` proceeds, says plainly that it released without a
   finished gating run, and is refused once the program has an earlier published release (an
   abandoned draft, a prerelease, or another program's release in the same repository does not count).
3. The `build` checks run (`ccid check`) with the credentials removed from their environment; they leave the
   release's files in `$CCID_RELEASE_DIR`: one flat directory, plain file names, no `SHA256SUMS`.
4. The draft `build-<commit>` is created (target: the commit) and every file is uploaded, checked by size on
   the release itself. The forge keeps the part of an interrupted upload, so a wrong-size asset of the draft
   is removed and uploaded again (four attempts, each followed by a look at the draft); an asset of the right
   size is never touched. A rerun for the same commit resumes: every asset the draft already holds must have
   exactly this run's bytes, else the run stops and names the way out (`ccid release discard`).

**A leg** (`ccid release leg <os>`) runs its declared check on its label with the credentials, the draft of
the commit must exist and be a draft. The check fetches what it needs and leaves its evidence in the draft:

```sh
"$CCID_BIN" release fetch ccvl-windows-x86_64.exe --into "$CCID_RELEASE_DIR"   # the read credential reads a draft
# ... test it, write the receipt ...
"$CCID_BIN" release put "$CCID_RELEASE_DIR/windows.receipt"                     # add, replace or leave identical
```

`put` changes a DRAFT only: a new file is uploaded, a file with other bytes is removed and uploaded again, a
file with the same bytes is left alone. A public release is final.

**`ccid release promote`** (the promotion)

1. The draft of the commit is downloaded (the runner's read credential; the job token cannot read a draft).
   Draft-only assets are then deleted from the draft: `[release] scratch = ["macos-tests-*"]` lists globs over
   plain asset names for files that only the legs need (a test bundle built on Linux). They are uploaded and
   fetched like any file, but never reach the seal, `SHA256SUMS` or the public release. A glob that also matches
   a declared manifest or `SHA256SUMS` is a config error.
2. The `seal` checks run on that directory. They derive the declared `manifests` from the evidence and
   refuse (exit non-zero) a release whose evidence is incomplete. They may change nothing else: a changed,
   removed or added file that is not a declared manifest stops the promotion.
3. The manifests that differ from the draft's are replaced in the draft, then `SHA256SUMS` (coreutils
   format, byte order, over every other asset) is written and replaced if it differs. These are the only
   replacements promotion makes, and only while the release is a draft.
4. The draft must hold exactly the sealed files; the version must still be free and the source must still
   be main. The draft is renamed to `v<version>` (name `<version>`), which creates the tag on the commit,
   and the public release is checked.

A repeat of the promotion finds the public release and verifies its `SHA256SUMS`; it releases nothing again.

## The environment of a check

| variable | meaning |
|---|---|
| `CCID_RELEASE_DIR` | the directory the check works in (build: the files of the release; leg: scratch; seal: the downloaded draft) |
| `CCID_RELEASE_VERSION`, `CCID_RELEASE_CLASS`, `CCID_RELEASE_KIND`, `CCID_RELEASE_COMMIT` | what is released |
| `CCID_RELEASE_PLATFORMS`, `CCID_RELEASE_LEGS` | the platform set and the legs of this version, space separated |
| `CCID_RELEASE_MANIFESTS` | the declared manifests, space separated |
| `CCID_BIN` | this ccid, for `release fetch` and `release put` |
| `CARGO_INCREMENTAL=0`; `RUSTC_WRAPPER`, `RUSTC_WORKSPACE_WRAPPER`, `CARGO_BUILD_RUSTC_WRAPPER`, `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` set to the empty string | the same compile settings on every machine, whatever the job's environment says, so that a release's bytes do not depend on where it is built (a slot's incremental compilation and compiler-cache wrapper change them). Empty is not unset. Only release checks get them; ordinary checks keep their own. |

The forge is `GITHUB_SERVER_URL` and `GITHUB_REPOSITORY` (the runner sets both) with the job token
(`CCID_FORGE_TOKEN`). The read credential is the file named by `CCID_FORGE_READ_TOKEN_FILE`, else
`$CREDENTIALS_DIRECTORY/forgejo-ci-read`. Build and seal checks do not see any of these credentials.

## Libraries: the `pack` check

A library's release is its registry packages. They are made ONCE, by the release run, before anything is public
(R23); the registries, the forge release and every copy then carry the same files (R8, R24, U6). A repository declares
one check of `kind = "pack"` and names it in `[release] build`:

```toml
[checks.pack]
kind = "pack"
crates = "."                        # the directory of the published crate's Cargo.toml
npm = "js/@corbet-labs/cgreet"      # the directory of its package.json
jsr = "js/@corbet-labs/cgreet"      # the directory of its jsr.json / deno.json(c)
pypi = "py"                         # the directory of its pyproject.toml

[release]
kind = "library"
version = "Cargo.toml"
registries = ["crates", "npm", "jsr", "pypi"]
build = ["pack"]
```

| key | file left in `$CIDR_RELEASE_DIR` | how |
|---|---|---|
| `crates` | `<name>-<version>.crate` | `cargo fetch --locked`, then `cargo package --locked --offline` from the clean checkout (never `--allow-dirty`) |
| `npm` | `<name>-<version>.tgz` (`@scope/name` as `scope-name-<version>.tgz`) | the commit's files (`git archive`), `bun install --frozen-lockfile` or `npm ci`, then `npm pack` (so `prepack` builds) |
| `jsr` | `<scope>-<name>-<version>.jsr.tar.gz` (`@scope/name` with the `@` dropped and the `/` a `-`) | the same files, collected as `deno publish` collects them (below), written reproducibly |
| `pypi` | `<norm>-<version>.tar.gz` and `<norm>-<version>-py3-none-any.whl` | the same files, `uv build --no-config --build-constraints build-constraints.txt --require-hashes` |

The rules, all refused when the manifest is read (`render --check`, `release version`, `preflight`) or before any
tool runs:

- The keys name exactly the registries of `registries` without `aur`: a registry with no key is "published, never
  packed", a key with no registry is "packed, never published". A native wheel is a
  binary with platforms (R21), not a library pack: any file other than the two above is refused by name.
- A `jsr` key names the package directory whose config (`jsr.json` or `deno.json`/`deno.jsonc`: `name`
  `@scope/name`, `version`, `exports`) `deno publish` would publish. The pack collects exactly the files
  publish collects: the config's `publish.include` (a closed set) and `publish.exclude` over the top-level
  `exclude` (last match wins, `!` re-includes), the `.gitignore` files of the package and its ancestors up to
  a `.git` boundary (an explicitly included plain path overrides them), with `.git` and `node_modules`
  directories skipped, symlinks skipped with one warning line each, and `.DS_Store`/`.gitignore` files
  dropped; of `vendor/` only what `deno publish` skips (the resolved workspace vendor directory when the
  workspace config sets `vendor = true`, plus the package-local `vendor` exclude a package config's own
  `vendor = true` adds) — a directory named `vendor` elsewhere in the package is collected. Publish
  globs match case-insensitively. The config file itself and a licence file (stored at `/LICENSE` when it
  comes from outside the package) are force-included. Paths must be valid JSR package paths. Modules are
  stored verbatim: a bare specifier an import map or a `package.json` would resolve — which
  `deno publish` rewrites in the uploaded files — is refused, naming the file. The tarball is written
  reproducibly (sorted `./<path>` entries, mtime from `SOURCE_DATE_EPOCH`, uid/gid 0, mode 0644, a gzip
  header with no name and mtime 0 from `flate2`), so two packs of a commit are byte-identical; JSR stores
  and compares the files per entry (the version manifest's per-path sha256), and the publisher uploads
  this file byte for byte and compares those digests.
- The pack check belongs to `build` and is the only one. It is never a check of a job: a commit's verify does not pack
  (A8), and a pack is never cached, because the release run makes its files from the commit.
- Every package carries the release version (`Cargo.toml` `[package].version`, `package.json` `version`,
  the JSR config's `version`, `pyproject.toml` `[project].version`); a workspace-inherited or `dynamic` version cannot be released.
- The Python build backend is pinned by hashes in `<pypi>/build-constraints.txt`, a lock file (`uv pip compile
  --universal --generate-hashes`) refreshed with the other locks (R48), so no build input is resolved at release time.
  `SOURCE_DATE_EPOCH` is the committer time of the commit: packing the same commit twice gives the same bytes.
- A pack runs with the release build's environment, which has no credentials; the only network use is the fetch of what
  a lock names (the crates, the npm packages, the pinned build backend).
- bun, uv and npm work from caches of the pack's own (empty at the start, gone with its scratch directory), never from
  a cache the runner shares with other jobs. uv fetches no Python interpreter (`UV_PYTHON_DOWNLOADS=never`) and uses none
  of its own managed ones (`UV_PYTHON_PREFERENCE=only-system`): the Python is one the runner provides. The cargo home
  and the tools' configuration files (`~/.npmrc`, a global bunfig) are not made private: they stay the runner's own.
- A runner has no `uv` on the job `PATH` by default, so a package that packs with uv declares it under
  `[runtime] tools` (`tools = ["uv"]`, see [job-runtime.md](job-runtime.md)), which provisions the pinned uv
  for the release build. `--require-hashes` is the flag both that uv and later versions read; the build
  constraints must still carry hashes. A packer that cannot be started because it is not on `PATH` fails
  naming the program and this remedy.

A pack that fails stops the release run before the draft exists, so nothing becomes public. The publisher on the
datacenter side downloads the public release `v<version>` and uploads exactly these files, after checking them against
its `SHA256SUMS`.

The pack check reads the release directory from `$CIDR_RELEASE_DIR` first and `$CCID_RELEASE_DIR` second (the same
for `VERSION` and `COMMIT`): cidr sets the first, the old flow the second. Messages name `$CIDR_RELEASE_DIR`.

Converted to `.ci/release.toml`, a library is one program of `kind = "library"` under one tag `v<version>`
(`<product>-v<version>` only for a declared product): `name`, `version`, `build` (the pack check as a
`ccid check --repo . --check <name>` argv), `channels` (the `registries`), and `packages` read from the keys
of every pack check in `build`, in publish order (crates first, then npm, then jsr, then pypi). Each package is
`{ registry, name, file }` with `{version}` in the file: `crates` from that directory's `Cargo.toml`
`[package].name` as `<name>-{version}.crate` (a pack check packs that one crate, so several crates come
from several pack checks; a crate that depends by path on another packed crate, directly or through `{ workspace = true }` (resolved in the workspace its `package.workspace` names, else the nearest), outside
dev-dependencies, comes after it, ties by name, a cycle refused by name), `npm` from `package.json` `name`, `@scope/name` as
`<scope>-<name>-{version}.tgz` (the `@` dropped, the `/` a `-`), otherwise `<name>-{version}.tgz`, `jsr` from that
directory's `jsr.json`/`deno.json(c)` `name` as `<scope>-<name>-{version}.jsr.tar.gz`, and
`pypi` from `pyproject.toml` `[project].name` as `<norm>-{version}.tar.gz` and
`<norm>-{version}-py3-none-any.whl` with `<norm>` the PEP 503 form (lower case, every run of `-`, `_` and `.` as one `_`, as
pack.rs writes it). `aur` goes into `channels` with no packed file, as the pack rules above say.
A registry with no pack key and no such rule is refused with its reason (for `jsr`, naming the pack `jsr` key to add).

## Binaries: the `ccmp` check

A binary release is built by the `ccmp` library: one check of `kind = "ccmp"` names the cargo binaries to ship, and the release
run builds them for every platform it names. It runs only inside a release build (the release tool marks it with
`CIDR_RELEASE_DIR`, `CIDR_RELEASE_VERSION` and `CIDR_RELEASE_PLATFORMS`); outside one it refuses with that message. It is never
a check of a job and never cached: it takes no `cache` key at all (`cache = true` and `cache = false` are both refused).

```toml
[checks.release-build]
kind = "ccmp"
bins = ["mytool"]                          # required, non-empty: the cargo binaries to ship
packages = ["mytool"]                      # optional: cargo -p selection
rows = { "linux-x86_64" = "linux-x64-musl" }   # optional: platform -> ccmp row id, where the table's own
                                                # id or alias would differ
```

For each platform, the row is the `rows` override when declared, else the ccmp table's row for the platform id or
one of its aliases (`linux-x86_64` is `linux-x64`); an unknown platform or row is refused by name, and `rows` values
must be rows of the table. A platform id must not silently change libc, so a release that ships musl declares the musl
row explicitly. Each binary is installed in `$CIDR_RELEASE_DIR` as `<bin>-v<version>-<row triple><exe suffix>`
(mode 0755 where the system has modes), one line per file with its sha256. The tools the row's driver needs come from the `CCMP_TOOLS` file.

## Moving to `.ci/release.toml`

`ccid release convert --repo . --name <program> --artifact <platform>=<template> …` (add `--write` to write `<repo>/.ci/release.toml` instead of printing it) converts `[release]` / `[release.<product>]` into `.ci/release.toml` for cidr's release flow, keeping each named check as a `ccid check --repo . --check <name>` argv. An `--artifact` spec is `[<program>/]<platform>=<template>` (without `<program>/` it applies to the single form's `--name`) and names a file the build writes, with `{version}` for the version; an `--upstream` spec of the same form names a pinned upstream bundle the build ships, named by its upstream version and so without a placeholder (`{ upstream = "<name>" }` in the file); when `--upstream-pin <platform>=<path>` (the same `[<program>/]<platform>=` form) names the pin file the build script sources, the name may instead hold `{key}` placeholders, each replaced by that key's value from the pin file (`pin = "<path>"` in the file), so a pin bump changes one file: `{ upstream = "seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz", pin = "patches/seaweedfs.pin" }`. Without a pin the name holds no placeholder, as before; a pin for a name without one, an upstream name with placeholders and no pin, and a second pin of one platform are refused. Every declared platform needs at least one; a platform given once with an own file is written as one name, otherwise as a list, own files first. A name given twice is refused. A single `[release.<product>]` is written with `product = true`, so it keeps its tag `<product>-v<version>`; several products are products anyway, and the single `[release]` form releases as `v<version>`. A `kind = "library"` release converts to one `kind = "library"` program (above) instead of an artifact per platform, and its `registries` become `channels`; non-empty `registries` on a binary are still refused. `convert` does not edit `.ci/ccid.toml`: remove `[release]` by hand, add `[publish]` and re-render. The checks stay: cidr runs them. Under cidr a build, leg or seal command holds no forge token, so a check that itself fetches from or puts into the draft (`ccid release fetch`, `ccid release put`) must leave that to cidr's own steps (`leg fetch`, `leg put`) before the repository moves. A check that cidr's release runs (it sees `CIDR_RELEASE_DIR`, or the transition alias `CCID_RELEASE_DIR`) is handed this ccid as `CCID_BIN`, as the old flow did; a converted script reads cidr's own `CIDR_RELEASE_*` names, so the aliases can be retired.

## Locks

A release never moves a lock and never pushes to `main` (R48, A2): it builds the commit it was
dispatched on, with the committed locks (`--locked`). Locks move only through the repository's normal flow:
`ccid lock-refresh` (event-driven, or the daily run of R49) commits a lock-only change that lands like any
other change, and its own verify run is the proof. A lock that is behind at release time is released as
committed; advisories stay a check on every commit, so a vulnerable lock is red before any release.

## JSR

`jsr` is a packed registry like the others: a pack check's `jsr` key names the package directory, and the
pack makes `<scope>-<name>-<version>.jsr.tar.gz`, the tarball `deno publish` uploads (above). The upload
goes through JSR's HTTP API with the credential read from a file (the `Authorization` header from a file
for `curl`): `deno publish` takes the token only as `--token <value>`, and a key never goes into a command
line there. That upload runs in the host unit that publishes the release ([pipeline.md](pipeline.md)),
which holds the token as a systemd credential; no workflow job holds it. The publisher uploads the pack's
file byte for byte and identifies a published version by comparing the per-file sha256 of its entries with
the version's published manifest. The workflow `.github/workflows/jsr-publish.yml` that earlier releases
rendered (GitHub's OIDC) stays retired ([mirror-forges.md](mirror-forges.md)).

## Copies on other forges

The release is built and published once, on the primary forge. Its files reach every copy by an upload made from
the primary's side (R8, R45); no job runs on a copy and ccid renders nothing for one ([mirror-forges.md](mirror-forges.md)).

## Commands

```
ccid release version | platforms [--repo .]
ccid release preflight [--repo .] [--commit SHA] [--first-release-without-ci]
ccid release build [--first-release-without-ci] | promote [--repo .]            (the jobs; started by ccid job-run)
ccid release leg windows|macos [--repo .]          (the jobs; started by ccid job-run)
ccid release put FILE... | fetch [NAME...] --into DIR | discard | sums DIR
```

**Resuming a draft.** A rerun of `release` for a commit whose draft exists keeps what is compatible and refuses the
rest: an asset with this run's bytes stays; a truncated part of an interrupted upload (shorter, and a byte prefix of this
run's file) is removed and uploaded again; a declared manifest stays whatever the legs added to it; a receipt stays when
`[release] receipts` (globs) names it and its `receipt_identity` keys (source commit, platform, checksum) agree, because
run, job and time keys are the run's own identity; the receipts of the legs, which the build never writes, stay.
Everything else is refused as before. All forge calls of the release path retry a transient transport error (curl 6, 7,
18, 28, 35, 52, 55, 56) up to five times with growing pauses: GET and HEAD always, any other method only on 7 (refused,
nothing sent), since a reset after a POST left may have been applied.

`discard` deletes the draft of the commit (never a public release); use it when a failed run left a draft
whose bytes the next run will not match (a receipt that carries the run's identity).

## The macOS leg needs a macOS ccid

A job of the label `macos` starts by finding a ccid on the release channel. How the macOS binary is built, tested and
put on the channel, and what the clone's runner environment must provide: [darwin.md](darwin.md).

## Moving a repository onto it

`ccid surface plan` shows the files the table replaces. With `[release]` declared, the hand-written
`.forgejo/workflows/release.yml`, `release-macos.yml`, `.github/workflows/release.yml` and
`.ci/release-check.py` are legacy files that render replaces or deletes (without the table they are refused,
so a repository never loses its release before it has a new one). Check that `registries` names every
registry the old workflows published to. The GitHub release workflow of a JSR library published both Cargo and
JSR; JSR is now left out until it can be published from our side (see JSR above).
A library's own packing code (a `release-check.py`, a `publish.py`, the packing steps of a GitHub release workflow)
goes with them: `kind = "pack"` makes the files, the publisher uploads them.

At `render_schema = 3` the notes end with a "Security and dependencies" section ([security.md](security.md)); a fork gets none. Under cidr, every promoted release carries a `release-record.json` written by the release itself (covered by `SHA256SUMS`), and ccid's own releases do too, so the channel guard reads each row's record anonymously from the public forge release instead of a staged file.
