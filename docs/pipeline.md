# Release and delivery as jobs of the repository's pipeline

A repository that declares its releases in `.ci/release.toml` (the release tool) and its deliveries in `.ci/delivery.toml`
(the delivery tool) gets native Forgejo Actions workflows for them, rendered by `ccid render` like every other CI file
(`render_schema` 2 or 3).

| Declaration | Table in `.ci/ccid.toml` | Workflow |
|---|---|---|
| `.ci/delivery.toml` (targets) and `.ci/release.toml` (the worker programs they deliver) | `[deliver]` | `.forgejo/workflows/deliver.yml` |
| `.ci/release.toml` (binary, crate, npm, pypi and library programs) | `[publish]` | `.forgejo/workflows/release.yml` (or `release-<program>.yml`) |

Neither table, nor either declaration file, changes anything for a repository that does not use them. A repository that has
`.ci/delivery.toml` but no `[deliver]` (or the other way round), or a program to release in `.ci/release.toml` but no `[publish]`,
is refused, so a delivery or a release is never silently missing.

## Publication and delivery are host units

No registry, provider or signing credential is an Actions secret, ever. A run of a push to ANY branch, and of a pull request of the
same repository, receives the repository's secrets, and the forge cannot scope a secret to a branch, a tag or an environment; the
runners are host runners, with no isolation between jobs. So the keys live where a branch cannot reach them: in a HOST UNIT on the
build host that holds them as systemd credentials. A job can only START the unit (the runner account may start exactly its
templates, for a 40-hex instance), and the unit checks every gate again from its own fetch: the commit is signed by an allowed key
and is on main, the CI statuses are green, the release record's hashes hold. The host side is a PAIR of units: a build unit without
any credential, which checks the commit itself (signed by an allowed key, on main, CI green) and only then runs the repository's
build into a spool only it can write, and a unit that holds the keys, checks the same gates again from its own fetch, never runs
repository code, and publishes or delivers. The workflow's own builds are CI checks and never the source of what goes out; their
LAST job holds no key and only hands a request to the units:

| | Job | Starts | Request file (in `$CCID_RELEASE_REQUEST_DIR` or `$HOME/requests/release`; `$CCID_DELIVERY_REQUEST_DIR` or `$HOME/requests/delivery`) |
|---|---|---|---|
| release | `handoff` after `promote` | `<unit>@<commit>.service`, default unit `release-publish` | named `<commit>`: `REPO=<owner/name>` and `TAG=<tag>`, the tag the release tool's upload names in its outputs (`v<version>`, or `<program>-v<version>` for a product: several programs, or one that declares `product = true`) |
| delivery | `deliver-<target>` after `build` | `<unit>@<commit>.<target>.service`, default unit `delivery` | named `<commit>.<target>`: `REPO`, `TARGET`, `RUN=<run id>-<attempt>` |
| rollback | `rollback-<target>` (dispatch on main) | `<unit>@<commit>.<target>.rollback-<run id>.service` | as a delivery, plus `ROLLBACK_TO=<version id>` (a plain version id: letters, digits, `.`, `_`, `-`) |

The unit's name is the `unit` key of `[publish]` / `[deliver]` (a lowercase name with digits and hyphens), and the command that starts
it is the `start` key (default `systemctl`, found on `PATH`; a path for a host where it is not): `<start> start --no-block
<unit>@<instance>.service`. The job returns at once and the unit queues its own runs. The runner account may start exactly the unit
templates for a 40-hex instance (a rule of the host, not of ccid). The release unit exists on some hosts today; the delivery unit is
not deployed, and the request shape above is the proposal it is built to. ccid refuses the keys earlier drafts took (`secret`,
`package_secret`, `permit_repo`, `fetch_keys`, `deadline_secs` of `[deliver]`; `read_secret`, `package_secret`, `*_secret` and the tap
repositories of `[publish]`), naming this route.

### The unit's contract: the request is an untrusted claim

The request directory is writable by every job of the runner account, and a job of ANY branch of the repository can start the
unit. So the unit treats everything in a request (`REPO`, `TARGET`, `RUN`, `ROLLBACK_TO`) and the instance name as UNTRUSTED claims
and re-derives or verifies each one:

| Claim | Verified or re-derived from |
|---|---|
| the repository | the repository the unit fetches the commit from, read from the forge: never the repository named in a request file it did not check |
| the commit | the commit's signature (an allowed key) and that it is main's head or an ancestor of it, read from the forge |
| the target | the permit of the product family, which names the targets, their accounts and Workers; a target the permit does not name is refused |
| the bundle | what the build unit built from the verified commit into its spool: `SHA256SUMS` and `release.json`, hash by hash, before anything is unpacked (never a bundle a workflow run made) |
| the CI status and the version to roll back to | the commit statuses of the forge; a rollback version only from the versions the Worker holds |
| the run id | used only to name the journal; a repeated one is refused, never overwritten |

The unit that holds the provider's token never builds: the product's build code (and its dependencies' build scripts) must never
run beside a credential. The build unit has none. The delivery workflow's `build` job is a CI check: it holds no credential and
nothing it makes goes out.

## Delivery: `[deliver]`

```toml
[deliver]
unit = "delivery"        # optional: the template of the host unit that holds the provider's token
start = "systemctl"      # optional: the command that starts it
destination = "unit"     # optional: where what is delivered comes from; "unit" (the default) is the host units' own build
```

The targets are the file's: every `[[target]]` of `.ci/delivery.toml` must use the `cloudflare-worker` driver and name a
`kind = "worker"` program of `.ci/release.toml`.

```text
push to main:   build (the check, no credential) -> deliver-<target> (starts the unit)
dispatch:       rollback-<target>                   (starts the unit with the rollback request)
```

* `build` runs the repository's code (the release tool's `worker build`) in a job that holds no credential. It is the CI check that
  the release builds; nothing it makes is handed on, because a build the workflow runs is never the source of what goes out.
* The destination names where what is delivered comes from. `unit` (the default) is the host units' own build: the build unit
  builds from the commit it verified, the unit with the keys delivers it. The two other values are the weaker routes (only the
  plain lowercase word is a destination: `Release` or ` release ` is refused):
  * `release` is for a deployment that has no host unit. A `release` job between `build` and `deliver-<target>` puts the bundle,
    `release.json` and `SHA256SUMS` into a forge release of this repository with the job token
    (`cidr worker publish --to-release --out DIR --forge URL --repo OWNER/NAME --program P --commit SHA --token-file F`), and records the
    digest of its `SHA256SUMS` as the commit status `release-sums/<tag>`, so the job holds `contents: write` and `statuses: write` (main only). It is the
    weaker route: every workflow run of a repository holds a job token that can write its releases, so the bundle the delivery side
    fetches is an untrusted source. It is rendered while the release tool this ccid renders for has `worker publish --to-release`
    (since cidr e683837): the declared flags of that tool (`CIDR_FLAGS` in `crates/ccidmain/src/render/pipeline/tools.rs`, held equal
    to the `tools.cidr` revision of `channel.json` by a test) are the one place that turns it on; without the flag it is refused at
    render time, as a job that could only fail at run time is never rendered.
  * `package` is refused: the job token cannot write generic packages on this forge, and no package credential reaches a job.
* `deliver-<target>` and `rollback-<target>` hold nothing and run on `linux`: one `handoff` step, after the check. The
  build unit verifies the commit and builds; the unit with the keys verifies the gates and the build's hashes (the contract above),
  reads the permit from the product family's private declarations repository with its own read key, runs the delivery tool with the
  provider's token, and sets the commit status `delivery/<target>` (`pending` with `awaiting the permit` or `awaiting first activation` when the permit says so).
* `deliver-<target>` of a newer push waits for the one running (`concurrency: deliver-<target>`, no cancel); the delivery tool ends
  "superseded" through its own comparison with the live version.

## Release: `[publish]`

```toml
[publish]
unit = "release-publish"   # optional: the template of the host unit that publishes the channels
```

The programs are the file's: `kind = "binary"`, `"crate"`, `"npm"`, `"pypi"` or `"library"` programs get a workflow each (`release.yml`, or
`release-<program>.yml` when the file declares several). A `library` program is released like a binary without legs: preflight,
build, upload, promote (with the always-rendered Seal step), handoff. Programs of every other kind (Worker bundles belong to `[deliver]`) are
neither rendered nor removed. `[publish]` and the older `[release]` table both render `release.yml`; a repository has one.

A release is cut by a deliberate dispatch on `main`, as ever; a push does not release.

```text
preflight -> build -> upload -> leg-windows -> leg-macos -> promote -> handoff
```

| Job | Steps | Credential |
|---|---|---|
| `preflight` | tools, source, `release preflight` (the source is main, the version is free, no red verdict) | the job token |
| `build` | tools, source, the leg plan, `release build --out` (the repository's code), the build handed over as an artifact | none |
| `upload` | tools, source, the build of this run, `release upload --from` (the draft of the exact commit, every file checked by size) | the job token |
| `leg-<os>` | on that OS label, only when the version holds a platform of it (the `build` job says so in its outputs), one after the other: `leg fetch`, `leg run` (the leg's command), `leg put` | the job token, except `leg run`: none |
| `promote` | `stage`, `seal` (always: it runs the repository's seal command when one is declared, checks that only the declared manifests changed and writes the marker `promote` requires), `promote`: the draft becomes the public release, then the commit status `release-sums/<tag>` (the digest of its `SHA256SUMS`, written once; the publish unit and cidd compare it) | the job token (`statuses: write`, only this job), except `seal`: none |
| `handoff` | after `promote`, on main only: writes `REPO=<owner/name>` and `TAG=<tag>`, the tag the release tool's upload names in its outputs (`v<version>`, or `<program>-v<version>` for a product: several programs, or one that declares `product = true`) to the request directory and starts `<unit>@<commit>.service` | nothing |

The release workflow ends in the hand-off like the delivery: `handoff` holds no key, and what the run builds before it is the CI check
of the release, never the authority for what is published; the host side verifies the commit itself (signed by an allowed key, on
main, CI green) before it publishes any channel.

Every step of the tool runs with the run's commit in `CI_COMMIT_SHA`. The legs fetch the tool for their own label
(`CCID_TOOL_TRIPLE` of the runner); the release tool's names (`CIDR_*`) win over the old `CCID_*` ones, which are read for one
release cycle more. The read-only credential the release tool uses for the draft is the runner's own
(`$CREDENTIALS_DIRECTORY/forgejo-ci-read`, or the guest's on the macOS and Windows clones), never a workflow secret.

### A release job has the whole history

Every job of a release workflow fetches the commit with its whole history and every tag (the tags from the forge itself, a
runner's local copy can lag) and fails when it cannot: a repository may name its version from them or check it against them.
The delivery and check jobs fetch the one commit.

### The channels are declared, and published by the unit

One release table names every channel a program goes to: the forge release is every program's, the registry of the program's own
kind (`crate` to crates.io, `npm` to npm, `pypi` to PyPI) is implied, and further destinations are a `channels = [...]` list of the
program in `.ci/release.toml` (`jsr`, `typst`, `aur`, `deb`; a design key, the release tool refuses keys it does not know) and the
program's tables `[program.homebrew]` / `[program.scoop]`. ccid reads and validates them (a crate does not go to PyPI; JSR and Typst
Universe are for libraries, a Debian package and the taps for binaries; a binary goes to `crates`, `npm` or `pypi` when it declares
a package of that registry in `packages`, as the release tool takes it; a library goes to `crates`, `npm`, `pypi`, `jsr`, `aur` or
`typst` and never to the taps or `deb`; an unknown name is refused with the known ones) and lists
them in the workflow's header (`Declared channels: ...`), but renders no job for any of them: the unit publishes each one with a
journal per destination.

JSR was refused by ccid and failed on the publisher host: `deno publish` takes the token only as `--token <value>`, and a key never
goes into a command line. The table accepts `jsr` in `[release] registries` now; the upload through JSR's HTTP API (the
`Authorization` header read from a file) is the unit's.

`platforms` and `supported` of a program are the tool's to validate, with one exception: an Intel macOS platform is refused (the
`macos` label is an Apple-silicon machine, and an Intel build is never made on it).

An upstream bundle entry of `artifacts` (`{ upstream = "<name>" }`) may name a pin file (`pin = "<path>"`): each `{key}` of the name is then replaced by that key's value from the pin file (the shell-style file the build script sources: `#` comment lines and `key=value` lines, values optionally in double quotes), so a pin bump changes one file and the asset name follows. `ccid render` (and every verify's `render --check`) resolves the name the same way and refuses, naming the file and the key: a `{key}` the pin file lacks; a `pin` that is absolute, holds `..` or is missing; a `{` in an upstream name without a `pin` (an upstream name holds no placeholder otherwise), and a `pin` whose name holds no placeholder. An upstream entry without `pin` and without placeholders is unchanged.

## What the job token can and cannot do

Tested on the forge these workflows run on (Forgejo 17.0.2, throwaway repositories, deleted):

| Can | Cannot |
|---|---|
| read its repository; write commit statuses; dispatch workflows of its own repository; write releases and assets; read an existing private package of its owner, and a private cargo crate of its owner's registry | write generic packages (401 with every authentication form, in a user namespace and in an organisation, with `permissions: packages: write`); write repository contents; read another repository, even of the same organisation (404); read the secrets API |

That is why a credential that writes packages, or anything a branch must not get, is the host unit's and not a secret of a job.

### The source step

The source step passes the job token to ONE `git` command (`-c http.extraHeader=...`), so nothing is written to the repository's
configuration. The runner's git configuration may route the forge's address to a local copy that lags or does not hold a new
repository (a real run found this); the step asks again and then the forge itself with the system configuration off, like the check
shim.

### The name rule is defence in depth, not the boundary

The refusal of a secret named like a registry, provider or signing credential (`render` and `render --check`; the dotted and the
bracket form, and a computed name or `toJSON(secrets)`) is a rule about NAMES: a secret called `X1` that holds a registry token
passes it. It stops the mistake and the plain hand edit, and it makes the host-unit route the one the tooling points to. The
boundary is the host unit, which a branch can only start, not this check.

### Starting a tool with the read-only fetch keys: `ccid step-run`

`ccid step-run --fetch-key NAME --known-host LINE -- COMMAND` is the preparation `job-run` does for `fetch_keys` (key files, host
keys never accepted on first use, `GIT_SSH_COMMAND`, every `CCID_FETCH_KEY_*` removed from the command's environment) for one
command, with no checkout and no manifest; the command is exec'd. No rendered workflow uses it any more (the delivery tool runs in the host
unit). It stays as a documented subcommand for users: a job of any repository that has to start a tool that reads a private repository
over ssh with the read-only deploy keys of `fetch_keys` (tested, and the same preparation `job-run` gives a job).

### Assumptions about the runner and the forge

| Assumption | Where it matters |
|---|---|
| `actions/upload-artifact@v3` and `actions/download-artifact@v3` resolve on the runner | passing the build between jobs |
| `GITHUB_RUN_ID` and `GITHUB_RUN_ATTEMPT` are set (the step fails loudly otherwise) | the delivery request |
| `$GITHUB_OUTPUT` works, `bash` exists on the windows and macos labels, the runner's account may start the unit templates (a polkit rule of the build host) | the leg plan, the legs, the hand-off |
| `CCID_CHANNEL_URL`, `CCID_TOOL_ROOT` and, per tool, `CIDR_TOOL_URL` (the package base of that tool's releases) | the tools step |
| `CCID_RELEASE_REQUEST_DIR`, `CCID_DELIVERY_REQUEST_DIR` (or the default under `$HOME`) name a directory the runner account may write | the hand-off |

### The tools step

Every job that runs the release tool starts with `Fetch our tools`, the logic of the check shim for more than one tool: the channel file names a
revision and a sha256 per runner class, the binary is fetched by that digest into the runner's tool root and its digest
is checked on every run. `ccid` is the channel's own release (`default`, `classes`); any other tool is a member of the
channel, `tools.<name>`, with the same `default` and `classes`:

```json
{ "default": {...}, "classes": {...},
  "tools": { "cidr": { "default": { "revision": "<40 hex>", "sha256": "<64 hex>" }, "classes": {} },
             "cidd": { "default": {...} } } }
```

A tool's own variables (`CIDR_TOOL_ROOT`, `CIDR_TOOL_URL`, `CIDR_CHANNEL_URL`, and the same for `CIDD_`) win over the
`CCID_*` names the runner already provides; the `CCID_*` names are read for one release cycle more. The step exports
`CCID_BIN`, `CIDR_BIN`, `CIDD_BIN` and `CIDR_CHANNEL_FILE`.

## The secret-isolation rule

The risk that matters is code we did not write running where a credential is: a dependency's build script that arrives
through an automatic dependency update. The rendered workflows close it by construction, and `ccid render --check` enforces
it on the file in the repository, whoever wrote it. Every step carries its role as a comment above it (`# ccid-role:`):

| Role | Steps | May hold | Must |
|---|---|---|---|
| `code` | everything that builds, tests or runs repository or dependency code (`worker build`, a build, a leg, the seal) | no credential at all | start by removing every variable whose name contains TOKEN, SECRET, PASSWORD, CREDENTIAL, PRIVATE_KEY or API_KEY (any case); never be an action |
| `fetch` | our tools, the source, an artifact | the job token | never run a build, leg or seal command; never get a secret |
| `holder` | upload, the draft fetch and put of a leg, stage, promote: our own binary on files whose sums it checks | the job token | run `$CIDR_BIN`; never a build, leg or seal command; never an action |
| `handoff` | the last step of a release or delivery job: write a request, start the host unit | nothing at all | contain `systemctl start --no-block`; never run repository code or an action |

Beyond the roles: no job holds a credential at job level (not in `env`, not anywhere above `steps`); a delivery or rollback
job has no checkout and no `code` step; no workflow maps a secret whose name looks like a registry, provider or signing credential (`CRATES`, `NPM`, `PYPI`, `JSR`, `CLOUDFLARE`, `PUBLISH`, `SIGNING`, `GPG`, `AUR_`, `REGISTRY`, `PROVIDER`, `TAP_`, ...; the read-only `CARGO_REGISTRIES_<NAME>_TOKEN` of `fetch_tokens` is not one) and the refusal names the host-unit route; no step traces its commands (`set -x`); a checkout action must say
`persist-credentials: false`. The source step does not use a checkout action at all: it passes the job token to ONE `git`
command with `-c http.extraHeader=...`, so nothing is written to the repository's configuration and no later step finds a
credential in `.git`.

This is a rule about the workflows ccid renders, not a boundary: a branch can replace the workflow file, map the secret
anywhere and print it, because a run of a push to any branch (and of a same-repository pull request) receives the repository's
secrets and the forge has no way to scope a secret to a branch, a tag or an environment. A credential a branch must not obtain
lives where a branch cannot run: in a protected repository whose own runner serves that repository alone, or in a host unit. The
analysis is in the architecture notes (`SECRET-ENFORCEMENT`); ccid renders the workflow of such a repository the same way.

A violation in the committed file makes `ccid render --check` fail with the job, the step and what it exposes
(`...exposes a credential to code that must not hold one: job build, step Build site: runs repository code and is given a
credential (secrets)`); a plain `ccid render` writes the file again. A violation in what ccid itself would render is a
defect of ccid and fails the render.

### Code and holder steps in one job

A leg (`leg fetch`, `leg run`, `leg put`) and the promotion (`stage`, `seal`, `promote`) put a `code` step between two `holder` steps of
the SAME job: the leg's command and the seal run the repository's code on files the earlier step fetched, and the later step reads
back what they left. This is defence in depth, within the limit of a host runner: the `code` step never holds a credential (no
variable, none of the tool's token files exists during it), and the holder steps run after it, not beside it; but all three run as
one account in one workspace, so the code can leave files for the later step to read. cidr treats what it reads back as untrusted
(the leg's output is checked against the draft, the seal may replace only the declared manifests, `SHA256SUMS` is written by
cidr last). Putting the holders in jobs of their own would pass the draft between jobs as an artifact (hundreds of megabytes for a
cross-platform release), which is not free, so it is not done; where a job is already separate it is (`preflight`, `upload`, `handoff`).

A `code` step removes the credential variables instead of blanking them: the release tool refuses to start while one is
non-empty, and an unset variable shows in no environment listing. What it cannot remove is what the runner's account keeps
on disk (`~/.netrc`, `~/.git-credentials`, a git credential helper in the system or user configuration): a runner account
that holds none is the runner's duty. The acceptance probe below shows whether a step sees any.

### The acceptance probe

A throwaway step in the position of the build, after the source step, must print nothing and `0`:

```sh
git config --get-regexp 'extraheader|credential'
env | grep -ci -E 'token|secret|password|credential'
```

`tests/it/pipeline.rs` runs the rendered source step against a local repository and then the rendered build step with its
last line replaced by this probe, in an environment that carries every credential a runner gives a step; the same probe
without the step's preparation counts them.
