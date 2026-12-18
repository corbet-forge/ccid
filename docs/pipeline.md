# Release and delivery as jobs of the repository's pipeline

A repository that declares its releases in `.ci/release.toml` (the release tool) and its deliveries in `.ci/delivery.toml`
(the delivery tool) gets native Forgejo Actions workflows for them, rendered by `ccid render` like every other CI file
(`render_schema` 2 or 3). There is no delivery host, no service unit and no second mode: the job runs where the
repository's other jobs run.

| Declaration | Table in `.ci/ccid.toml` | Workflow | Tool |
|---|---|---|---|
| `.ci/delivery.toml` (targets) and `.ci/release.toml` (the worker programs they deliver) | `[deliver]` | `.forgejo/workflows/deliver.yml` | the delivery tool, through `ccid step-run` |
| `.ci/release.toml` (binary, crate and npm programs) | `[publish]` | `.forgejo/workflows/release.yml` (or `release-<program>.yml`) | the release tool |

Neither table, nor either declaration file, changes anything for a repository that does not use them. A repository
that has `.ci/delivery.toml` but no `[deliver]` (or the other way round), or a binary, crate or npm program in
`.ci/release.toml` but no `[publish]`, is refused, so a delivery or a release is never silently missing.

## Delivery: `[deliver]`

```toml
known_hosts = ["[git.example.test]:2222 ssh-ed25519 AAAA..."]   # top level, as for fetch_keys

[deliver]
secret      = "PROVIDER_DEPLOY_TOKEN"                            # the Actions secret that holds the provider's deploy token
permit_repo = "ssh://git@git.example.test:2222/owner/declarations.git"
fetch_keys  = ["DECLARATIONS_READ_KEY"]                          # read-only deploy key of that repository (an Actions secret)
deadline_secs = 120                                              # optional, 10 to 3600, default 120
```

The targets are the file's: every `[[target]]` of `.ci/delivery.toml` must use the `cloudflare-worker` driver and name a
`kind = "worker"` program of `.ci/release.toml`.

### The jobs

```text
push to main:   build (no credential) -> release (job token) -> deliver-<target> (the one job with the provider token)
dispatch:       rollback-<target>   (inputs: target, version)
```

| Job | Runs | Holds |
|---|---|---|
| `build` | the repository's code: the release tool's `worker build`, per program, in a step that has no credential in its environment; hands the files and their `SHA256SUMS` over as artifacts of the run | the job token only in the steps that fetch the tools and the source |
| `release` | our own tool: `worker publish` to the forge's generic package registry (it checks the sums first) | the job token |
| `deliver-<target>` | our own tool: `deliver`, with no checkout. The sums are the artifact of the `build` job of THIS run, never the registry's copy (the tool requires the two to be byte-identical, which proves nothing if both come from the registry) | the provider token and the fetch key, in the one `Deliver <target>` step |
| `rollback-<target>` | our own tool: `rollback --to-version`, on a dispatch on `main` | as `deliver` |

Every job runs on the `linux` label. `build`, `release` and `deliver-<target>` run on a push to `main` only; the
`deliver-<target>` of a newer push waits for the one running (`concurrency: deliver-<target>`, no cancel) and then ends
"superseded" through the tool's own comparison with the live version.

### Starting the delivery tool: `ccid step-run`

The delivery tool reads the permit from a private repository over ssh and needs `GIT_SSH_COMMAND` for that, which
`ccid job-run` prepares from `fetch_keys`. The deliver job has no checkout and no manifest, so `job-run` (which fetches
the commit and plans a declared job) does not fit; `ccid step-run` is the same preparation without them:

```sh
exec "$CCID_BIN" step-run --fetch-key DECLARATIONS_READ_KEY --known-host '<host key line>' \
  -- timeout --signal=TERM --kill-after=30 360 "$CIDD_BIN" deliver ...
```

It decodes `CCID_FETCH_KEY_<NAME>` into a 0600 file in a 0700 directory, writes the host key lines (never accepted on first
use), sets `GIT_SSH_COMMAND` to use only those, removes every `CCID_FETCH_KEY_*` variable from the command's environment
and execs the command (it is the process afterwards and receives the runner's signals itself). It refuses a pre-set
`GIT_SSH_COMMAND`, a missing secret and a malformed host key line.

### Timeout and signals

The job's `timeout-minutes` is the delivery deadline plus 300 s, rounded up to whole minutes (7 for the default 120 s).
Inside it `timeout` is a backstop: SIGTERM at the deadline plus 240 s, SIGKILL 30 s later, so the runner never kills the
tool first (a hard kill between promote and the end of verification would leave the new version live and unverified).
The tool's own deadline bounds the wait for the new version.

### A delivery that waits

`not_permitted` and `not_activated` end the tool with exit 0 and a pending commit status `delivery/<target>`
(`awaiting the permit`, `awaiting first activation`). The job stays green, so the last step of each delivery job, `Show the
delivery status`, reads the commit's statuses and prints that description into the log and the run summary.

### The job token and packages

On the forge these workflows run on (Forgejo 17.0.2, tested in throwaway repositories) the job token cannot write generic
packages (401, in a user namespace and in an organisation, with `permissions: packages: write` set); it can write commit statuses
and releases, read the repository and read an existing private package of its owner. The release files and the delivery journal
are generic packages, so `[deliver]` takes an optional `package_secret`, the Actions secret of a token that can write them; it
replaces the job token in the `release` job's publish step and in the delivery and rollback steps. Without it the job token is used
and those steps fail with 401.

### Assumptions about the runner and the forge

| Assumption | Where it matters |
|---|---|
| `actions/upload-artifact@v3` and `actions/download-artifact@v3` resolve on the runner | passing the files and the sums between jobs |
| `GITHUB_RUN_ID` and `GITHUB_RUN_ATTEMPT` are set (the step fails loudly otherwise, so a journal name is never reused) | the tool's `--run`: unique per attempt |
| the job token may write commit statuses and generic packages of the organisation, and read the repository (the jobs say so in `permissions:`) | status, journal, release files |
| `CCID_CHANNEL_URL`, `CCID_TOOL_ROOT` and, per tool, `CIDR_TOOL_URL` / `CIDD_TOOL_URL` (the package base of that tool's releases) | the tools step |

### The tools step

Every job starts with `Fetch our tools`, the logic of the check shim for more than one tool: the channel file names a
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

## Release: `[publish]`

```toml
[publish]
read_secret   = "FORGE_READ_TOKEN"      # optional: Actions secret of a read-only forge token (reads the draft)
crates_secret = "CRATES_IO_TOKEN"       # required when a program is a crate
npm_secret    = "NPM_PUBLISH_TOKEN"     # required when a program is an npm package
pypi_secret   = "PYPI_PUBLISH_TOKEN"    # required when a program is a Python package
jsr_secret    = "JSR_PUBLISH_TOKEN"     # required when a program lists the channel jsr
aur_secret    = "AUR_SSH_KEY"           # channel aur: the key that pushes the recipe (a file for the tool)
typst_secret  = "TYPST_PR_TOKEN"        # channel typst: the GitHub credential that opens the pull request, used only there
deb_secret    = "DEB_REGISTRY_TOKEN"    # channel deb: the package registry's token
homebrew_tap  = "owner/homebrew-tap"    # channel homebrew: the package-manager repository, on the same forge
homebrew_secret = "TAP_HOMEBREW_TOKEN"  # optional: the token that writes it (CIDR_TAP_TOKEN); else the job token
scoop_tap     = "owner/scoop-bucket"
scoop_secret  = "TAP_SCOOP_TOKEN"
package_secret = "FORGE_PACKAGE_TOKEN"  # optional: a token that can write generic packages (the job token cannot)
```

One release table names every channel a program goes to, and the release feeds all of them from the same built files, never
rebuilding. The forge release is every program's. The registry of the program's own kind (`crate` to crates.io, `npm` to npm,
`pypi` to PyPI) is implied; further destinations are a `channels = [...]` list of the program in `.ci/release.toml` (a design key:
the release tool refuses keys it does not know, so a repository can use it once the tool has it), and a tap is declared by the
program's table `[program.homebrew]` or `[program.scoop]` (what a formula or manifest needs beside the release record).

ccid renders a job for a channel only when the release tool has the command for it, and REFUSES the declaration of one the tool lacks (a job that can only fail at run time is never rendered):

| Channel | For | The tool's command | State |
|---|---|---|---|
| forge release | every program | `build`, `upload`, legs, `stage`, `seal`, `promote` | rendered |
| `homebrew`, `scoop` | binaries | `release tap <channel> --tap OWNER/NAME` (the formula or manifest is GENERATED from the release record and written to the tap repository; nobody edits it by hand; the credential is `CIDR_TAP_TOKEN`, else the job token) | rendered as `tap-<channel>`: `[publish] homebrew_tap` / `scoop_tap` name the repository, `homebrew_secret` / `scoop_secret` the optional token |
| `crates`, `npm`, `pypi` | implied by the kind | `release publish <channel>` | refused: the tool has no `release publish` yet |
| `jsr`, `typst` | libraries (Typst Universe is a paced pull request to the packages repository) | `release publish <channel>` | refused, as above |
| `aur` | any program | `release publish aur` | refused, as above |
| `deb` | binaries (the `.deb` is an asset of the build) | `release publish deb` | refused, as above |

The refusal names the program, the channel and the command the tool lacks (`program p goes to crates, but the release tool has no
`release publish crates` yet`), so a repository learns at `ccid render` what the tool cannot do yet. The generator for the publish
jobs exists and is tested with the commands switched on (the credential a file for that step only, `--token-file`, the job after
`promote`, its secret in that step alone, `[publish] <channel>_secret` required); `Channel::rendered` is the one place that turns a
channel on when the tool has its command. A destination that is deferred or stopped leaves the others green, and re-running its job
reads the journal and the destination and builds nothing.

JSR was refused by ccid and failed on the publisher host: `deno publish` takes the token only as `--token <value>`, and a key never
goes into a command line. The table accepts `jsr` in `[release] registries` now, and the pipeline's job hands the key to the release
tool as a file; the upload through JSR's HTTP API (the `Authorization` header read from a file) is the tool's.

`platforms` and `supported` of a program are the tool's to validate, with one exception: an Intel macOS platform is refused (the
`macos` label is an Apple-silicon machine, and an Intel build is never made on it).

The programs are the file's: `kind = "binary"`, `"crate"`, `"npm"` or `"pypi"` programs get a workflow each (`release.yml`, or
`release-<program>.yml` when the file declares several). Programs of every other kind (Worker bundles belong to
`[deliver]`) are neither rendered nor removed. Today only a binary can be released: the release tool has no command to publish a
library to a registry, so a crate, npm or PyPI program is refused (see the channel table).
`[publish]` and the older `[release]` table both render `release.yml`; a repository has one of them.

A release is cut by a deliberate dispatch on `main`, as ever; a push does not release.

```text
preflight -> build -> upload -> leg-windows -> leg-macos -> promote -> publish-<channel> ...
```

| Job | Steps | Token |
|---|---|---|
| `preflight` | tools, source, `release preflight` (the source is main, the version is free, no red verdict) | the job token |
| `build` | tools, source, the leg plan, `release build --out` (the repository's code), the build handed over as an artifact | none |
| `upload` | tools, source, the build of this run, `release upload --from` (the draft of the exact commit, every file checked by size) | the job token |
| `leg-<os>` | on that OS label, only when the version holds a platform of it (the `build` job says so in its outputs), one after the other: `leg fetch` (token), `leg run` (the leg's command: none), `leg put` (token) | per step |
| `promote` | `stage` (token), `seal` (the repository's seal command: none), `promote` (token): the draft becomes the public release | per step |
| `publish-<channel>` | one job per destination after `promote`; the tool publishes the release's own file, never a rebuild, and writes its journal and status | the job token (or `package_secret`) and that channel's credential, in one step |

A leg's command, the seal and the build never see a token; `leg fetch`, `stage` and `promote` get the optional read-only token
as a file (`CIDR_FORGE_READ_TOKEN_FILE`) that exists for that step only. A registry token reaches the one step that publishes
to that registry, becomes a file there (`--token-file`), and is removed from the step's environment before the tool starts.
Every step of the tool runs with the run's commit in `CI_COMMIT_SHA`. The legs fetch the tool for their own label
(`CCID_TOOL_TRIPLE` of the runner), the release tool's names (`CIDR_*`) win over the old `CCID_*` ones, which are read for one
release cycle more.

### What this renders and the tool does not yet do

The registry publish step follows the design of the release tool (`release publish <registry>`, the token from a file); the
release tool's own command, its flags and the kinds `crate` and `npm` are the tool's to define, and the rendered line
changes with them in one place (`src/render/pipeline/release.rs`). Until the tool has them, a repository declares only
what the tool already releases (binary programs).

## The secret-isolation rule

The risk that matters is code we did not write running where a credential is: a dependency's build script that arrives
through an automatic dependency update. The rendered workflows close it by construction, and `ccid render --check` enforces
it on the file in the repository, whoever wrote it. Every step carries its role as a comment above it (`# ccid-role:`):

| Role | Steps | May hold | Must |
|---|---|---|---|
| `code` | everything that builds, tests or runs repository or dependency code (`worker build`, a build, a leg, the seal) | no credential at all | start by removing every variable whose name contains TOKEN, SECRET, PASSWORD, CREDENTIAL, PRIVATE_KEY or API_KEY (any case); never be an action |
| `fetch` | our tools, the source, an artifact, the status summary | the job token | never run a build, leg or seal command; never get a secret |
| `holder` | publish, upload, deliver, rollback: our own binary on files whose sums it checks | the job token and secrets | run `$CIDR_BIN`, `$CIDD_BIN` or `ccid step-run`; never a build, leg or seal command; never an action |

Beyond the roles: no job holds a credential at job level (not in `env`, not anywhere above `steps`); a delivery or rollback
job has no checkout and no `code` step; no step traces its commands (`set -x`); a checkout action must say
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
credential (secrets.)`); a plain `ccid render` writes the file again. A violation in what ccid itself would render is a
defect of ccid and fails the render.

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
