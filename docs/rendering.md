# Generated job adapters

Repositories declare checks and jobs in `.ci/ccid.toml`. Add an immutable tool
pin to generate the manual execution adapter used by the existing staged-job
dispatcher:

```toml
[render]
tool_revision = "1234567890abcdef1234567890abcdef12345678" # replace with a verified ccid commit

[jobs.verify]
checks = ["test"]
workflow = "repository-jobs"
command = ["bash", ".ci/run.sh"]
```

```sh
ccid render --repo .
ccid render --repo . --check
```

`scheduler` defaults to `forgejo`; set `scheduler = "argo"` on an individual job
to select Argo. The generated `.ci/jobs.json` inventory retains each validated
job's scheduler, command, exact check selection, tool pin and manifest digest.
It contains no credentials, machine paths, timestamps or mutable branch pins.
The committed manifest remains authoritative.

The manual Crow adapter is retired: `ccid render` no longer emits a Crow
workflow, and obsolete generated adapters are removed on the next render. The repository inventory still records each validated job's scheduler,
command, exact check selection, tool pin and manifest digest. Argo continues to
use the installed shared job WorkflowTemplate through its existing dispatcher;
the repository inventory does not create a Kubernetes template. Forgejo Actions
jobs render to `.forgejo/workflows/<workflow>.yml`; see below.

## Secrets

A manifest declares no secret projection: `[render].secret_environment`, the job-level `secrets`
list, `tool_secret_binary`, `tool_secret_binary_sha256` and `resolver_token_secret` belonged to the
retired Crow adapters, and `ccid render` refuses each of them as an unknown key. What remains is
`fetch_keys`: a Forgejo job names the Actions secrets that hold read-only ssh deploy keys, and the
renderer adds one `CCID_FETCH_KEY_<NAME>: ${{ secrets.<NAME> }}` reference per name to the
`ccid job-run` step of that job, never a value:

```toml
known_hosts = ["[git.example.test]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"]

[render]
render_schema = 2

[checks.test]
kind = "commands"
commands = [["true"]]

[jobs.verify]
scheduler = "forgejo"
checks = ["test"]
workflow = "ci"
command = ["ccid:run-declared-checks"]
fetch_keys = ["READ_KEY"]
```

See "Read-only fetch keys and known_hosts" below. The other thing a job may name is a registry READ token,
`fetch_tokens` (next section). A credential for any other purpose (a release or publish token) belongs to a host unit that a job
only starts ([pipeline.md](pipeline.md)), never to a job; ccid never distributes tokens.

### A cached check never gets the fetch environment

`fetch_keys` give the job's own command `GIT_SSH_COMMAND` (the key files and the pinned host keys). A cached check runs with
only its declared environment (`cache_env`, plus the variables every check is keyed on), because a result keyed on the ambient
run state could not be shared; so a cached check that fetches over ssh fails at run time with "Host key verification failed",
while an uncached check of the same job fetches the same revision fine. `ccid render` and `ccid render --check` refuse it
instead: `check X is cached but uses ssh (...): job J declares fetch_keys ...`. The ways out are `cache = false` (or
`cache_pure = false`) on the check, or `cache_env = ["GIT_SSH_COMMAND"]`, which passes the variable but keys the check on a
value that changes every run (the key files live in a fresh directory), so it never hits. Declaring the fetch itself as an input
of a check, so that the environment is passed and the fetched revision enters the verdict key, does not exist today; the nearest
thing is `siblings` for a repository the job can read (the runner stages it with the job token, and
`CCID_SIBLINGS_REVISIONS` goes into `cache_env`).

The rule is per check and about what the check's OWN commands fetch over ssh, never about the job's `fetch_keys` alone: a cached
check of the same job that fetches nothing renders. Detected: a command of the check, or a repository script it names (one
level), that names an ssh URL, an scp-style git address or `GIT_SSH_COMMAND`, or runs `ssh`, `scp` or `sftp`. Not a fetch: git over
https, and a lock that names an ssh source (a check that only reads one fetches nothing at run time). Not detectable, and still
failing at run time: a fetch a tool makes itself from a lock or manifest (cargo, npm, pip, go, submodules), a script reached
through another script, an address built from the environment or a file the check reads, and ssh configured on the runner.

### Registry read tokens: `fetch_tokens`

A Forgejo job that reads a private crate from the forge's cargo registry names the registry:

```toml
[jobs.verify]
scheduler = "forgejo"
checks = ["test"]
workflow = "ci"
command = ["ccid:run-declared-checks"]
fetch_tokens = ["example-crates"]   # cargo registry names, as in .cargo/config.toml
```

For each name the renderer adds `CCID_FETCH_TOKEN_<NAME>: ${{ secrets.CARGO_REGISTRIES_<NAME>_TOKEN }}` to the `job-run`
step (`<NAME>` is the registry name in upper case, `-` as `_`: `EXAMPLE_CRATES`), never a value. The secret holds a READ token;
who owns it is the forge's declaration of Actions secrets, not the repository. `ccid job-run`

1. refuses a missing or empty secret (the error names the secret and the variable, never a value);
2. refuses to go on while the checkout's `.cargo/config.toml` names a credential provider, a credential process or an alias of
   one (`cargo fetch` reads that file, and the token must not reach a program the checkout chose);
3. runs `cargo fetch --locked` once, with `CARGO_REGISTRIES_<NAME>_TOKEN` in that process alone (inside the check-shell when
   the repository has one); a failing fetch fails the job;
4. runs the job command with `CARGO_NET_OFFLINE=true` and none of the secrets: the build, its scripts and its tests read the
   crates the fetch left in the cargo home and never see the token.

#### The job token, and a private git dependency

What the forge lets the job token do was tested on 2026-12-18 in throwaway repositories (Forgejo 17.0.2; all deleted):

| What | Result |
|---|---|
| read a private cargo crate of the repository's OWN organisation with the job token (`cargo generate-lockfile`, `cargo fetch --locked`, then `CARGO_NET_OFFLINE=true cargo fetch --locked`) | works; the token is accepted as `Authorization: <token>` and as `Bearer <token>` |
| read ANOTHER private repository of the same organisation with the job token (git over https, or the API) | does not work: the API answers 404, git fails; the job token is bound to its own repository |
| the runner's git configuration routes the forge's address to a local copy that does not hold a new repository yet | the fetch of a new repository failed ("correct access rights"); the source step of the pipeline workflows falls back to the forge itself, as the check shim does |

So a private REGISTRY crate of the same organisation needs no secret: `fetch_job_tokens = ["example-crates"]` reads it with the job
token (the shim already maps `CCID_FORGE_TOKEN`), with the same fetch first, offline after, as `fetch_tokens`. A crate of another
organisation needs a token that can read it (`fetch_tokens`, a secret). A private GIT dependency cannot be read with the job
token, so it is fetched over ssh with the read-only key of `fetch_keys`:

```toml
[jobs.verify]
fetch_keys = ["READ_KEY"]       # the read-only deploy key; known_hosts names the host
fetch_rewrites = [["https://git.example.test/owner/", "ssh://git@git.example.test:2222/owner/"]]
```

The manifest of the dependent keeps the dependency's https address (`git = "https://git.example.test/owner/dep.git"`); in the
dependency fetch only, git rewrites that prefix to the ssh address (`url.<ssh>.insteadOf <https>` in the fetch's own environment,
appended to any git configuration the job already has, and `CARGO_NET_GIT_FETCH_WITH_CLI=true`, since cargo's own git client does
not read it). The job command gets neither the rewrite nor an extra credential. Cargo's `credential-provider = ["cargo:token"]`
(its built-in provider, which runs no program) is allowed in the checkout's cargo configuration; every other provider, process or
alias, and an `include` of further configuration (which this check cannot read), still stops the fetch.

The registry's `index` is the repository's own (`.cargo/config.toml` or `CARGO_REGISTRIES_<NAME>_INDEX` of the runner): a
branch that points a registry elsewhere could send the token there, the same accepted exposure as a branch that edits its own
workflow (pipeline.md, "The secret-isolation rule").

## The one check-shell

A repository opts in with an empty table:

```toml
[check_shell]
```

Rendering then writes `.ci/check-shell.nix`, one generated file with one native
C/C++ toolchain family (nix gcc, with unwrapped clang for wasm32 targets and
libclang for bindgen), one nixpkgs pin and the native libraries the build
scripts discover through pkg-config. `ccid check`, `ccid cached` and the
declared command of `ccid job-run` run inside exactly that file whenever it
carries the render marker; a lane that evaluates the same file builds with the
same toolchain and libraries. A hand-written `.ci/check-shell.nix` is foreign
and is never entered or overwritten; a repository that removes `[check_shell]`
loses only the renderer-owned file. The generated file's content is the
release's template, so the pin and the library set cannot drift between
repositories.

Everything linked inside the shell carries a RUNPATH to each of the shell's
runtime library directories, so it starts without `LD_LIBRARY_PATH`. The
same directory list also reaches Cargo as host-target rustflags
(`-C link-arg=-Wl,-rpath-link,<dir>`), because Cargo's freshness check never
reads the linker environment: a changed shell therefore relinks an existing
target directory instead of keeping binaries linked against the previous
shell. Cargo puts rustflags into artifact file names, so the previous shell's
artifacts stay in a persistent target until something prunes them, as after
a toolchain change. A job that exports `RUSTFLAGS` replaces target rustflags
(Cargo's precedence) and loses this; append to
`CARGO_TARGET_<TRIPLE>_RUSTFLAGS` instead. `.ci/check-shell-probe.sh` holds
the contract for a fresh and for a persistent target.

`--check` fails on missing, changed or obsolete generated files without writing
anything. Normal rendering updates only files marked as renderer-owned and
removes obsolete generated Crow adapters after a workflow rename. Foreign
files and symlink destinations are refused before any changes. Migrate an
existing hand-maintained adapter by reviewing its differences and choosing a
new workflow name; the renderer does not silently take ownership of it.
Native platform and release workflows stay separately maintained.

Commit the manifest, inventory and generated adapters together. Rendered files
are deterministic for the manifest and renderer version; the tool pin should
refer to a worker-validated build that supports this adapter contract.

Every generated file with comment syntax (workflows, the check-shell, shell
scripts) carries, directly after its `# Generated by ccid render` marker line, one
stamp line naming the renderer that wrote it: `# ccid-render-stamp: <version>
<rev or ->`. The version is the released version of the ccid that rendered it
(`CARGO_PKG_VERSION`): the crate version is bumped only at a release, so a
build from an unreleased commit carries the last released version it descends
from. The revision is the short source revision the build named
(`CCID_SOURCE_REVISION` or `CI_COMMIT_SHA` at compile time), or `-` when none
is named; it is informational only and never compared. There is no commit
time in the stamp. ccid releases carry no pre-release tag, and the version
comparison is major.minor.patch only. Files without comment syntax (the
`.ci/jobs.json` inventory) carry no stamp. The stamp line is ignored when
bodies are compared -- `render --check` and the transitional comparison strip
exactly that one line, at that position, before comparing, and a file without
one compares as before -- so a stamp never drifts a fleet: `render` writes a
file only when its body (stamp excluded) differs, and then stamps it with the
running ccid; a file whose body is unchanged keeps its existing bytes, stamp
included. Before `render` writes any file it reads the stamps of the files it
would replace: if any carries a strictly higher version than the running ccid
it writes nothing and exits non-zero (2, the CLI's refusal code) with
`render: <file> was rendered by ccid <version> (<rev>), newer than this ccid
<version>; use the channel's ccid (the channel's default release) or a newer
one`. `render --check` never fails on the stamp alone: it compares bodies
with the stamp line ignored, and adds the same refusal only when the stamped
version is higher than its own **and** the body differs (an old ccid about to
"correct" a newer render). Equal bodies: the check passes, whatever the
stamp, and `render` leaves the file untouched. Obsolete files are covered
too: a file this ccid does not render (a workflow a newer ccid added, a
generated check-shell after `[check_shell]` was removed, a retired file)
would be deleted by `render` as the extreme case of a differing body, so a
strictly higher stamp on it refuses both `render` and `render --check` with
the same sentence, while an equal, older or missing stamp keeps today's
drift-or-delete behaviour. `ccid capabilities` prints `render-stamp` for a
ccid that writes the stamp and refuses as above, so a caller that relies on
the refusal (a fleet re-render, which must never render a repository down to
an older release) refuses a ccid without that line. A development build of the
released version (the same version, another revision) neither refuses nor is
refused by the release. A missing or malformed stamp is treated as oldest,
never an error.

Rollout: a ccid without the guard (including the channel's current one) sees
the stamp line as body drift, so no repository may be rendered with this
version before the channel names it; and a pre-guard ccid that renders removes
stamps silently, so the guard protects only once every cached ccid has it.

### Declared template transitions

A changed template (`crates/ccidmain/src/render/*`) changes the committed files of every
repository that renders it, and `job-run` checks them byte for byte, so a
channel bump would otherwise fail every such repository until each one is
re-rendered. A template change therefore declares a transition in
`render.rs` (`TRANSITIONS`): the template, the release whose renders carry the
previous body, and that body, kept under `crates/ccidmain/src/render/previous/`. `--check`
accepts a file this release renders with a declared previous body, lists it
under `transitional` in its report and says so on stderr; `render` writes
the current body, so a repository moves at its next normal render and a bump
re-stales nothing. Any other difference still fails. The pipeline tools-step body (`pipeline/tools.sh`, rendered into the deliver and release workflows) is declared the same way: its previous body (`previous/tools.sh`, the body of the channel's releases, `cf7fc47`, which equals `d489e3b`'s and `064471e`'s) is accepted as transitional.

The window is bounded by generation, not by date: one previous body per
template (the one the channel's release renders) and at most four
transitions. A later change of the same template replaces the previous body
with the then-released one, so a render two changes behind drifts. Remove a
transition once the fleet has re-rendered.

## The whole CI surface (`render_schema = 3`)

At `render_schema = 3` ccid owns every CI file of the repository: verdict jobs run per commit, other jobs by
hand, labels are `linux`, `windows` or `macos`, retired CI files go once their replacement is live, and
unknown ones are refused. `ccid surface report` and `ccid surface plan` show what a render does with each
file. See [surface.md](surface.md). Schemas 1 and 2 render byte for byte as before.

## The release flow

A manifest with a `[release]` table (`render_schema = 3`) gets `.forgejo/workflows/release.yml`: the release
job, the platform legs and the promotion in one run, ordered by `needs`. The jobs are planned from the table,
never declared. See [release.md](release.md).

## Release and delivery workflows

`.ci/delivery.toml` (with `[deliver]`) renders `.forgejo/workflows/deliver.yml` and `.ci/release.toml` (with `[publish]`) renders
`release.yml`: jobs of the repository's pipeline that use the job token alone and end by starting the host unit that holds the
publishing keys (no such credential is an Actions secret). See [pipeline.md](pipeline.md).

## Forgejo Actions

A job with `scheduler = "forgejo"` renders to a native Forgejo Actions workflow,
`.forgejo/workflows/<workflow>.yml`, instead of a Crow adapter. Jobs that share a
workflow name share one file; each job becomes a job of that workflow.

```toml
[jobs.verify]
scheduler = "forgejo"
runs_on = "linux"                       # runner label; default "light" (schema 3: linux, windows or macos; default linux)
submodules = false                      # default true: the checkout fetches the repository's submodules. false when the checks never read them (a submodule the job token cannot read fails every run on the clone)
checks = ["test"]
workflow = "ci"
command = ["ccid:run-declared-checks"]  # the only command a Forgejo job takes
paths = ["src/**", "Cargo.toml"]        # optional path filter of push and pull_request (all jobs of the workflow; never on pull requests for a workflow with a gating job)
events = ["push", "pull_request"]       # optional; default push, pull_request and manual
push_branches = ["main"]                # optional; default main
siblings = { cdate = "main", cink = "<40-hex commit>" }  # optional; see below
# top level (not inside the job), required when any job declares fetch_keys:
known_hosts = ["[git.example.test]:2222 ssh-rsa AAAA..."]  # required with fetch_keys; see below
```

The workflow runs on push, pull request and manual dispatch, cancels a
superseded run of the same ref, and fetches the exact commit with the job token.
It then runs `ccid check` from the pinned `tool_revision`. A manifest with
`[runtime]` gets the persistent job environment around that `ccid check`: state
root and lock, tools from the check-shell's nixpkgs pin, the toolchain lock (see
[job-runtime.md](job-runtime.md)); no job script is needed. The CI speed profile
is part of the workflow: no incremental state and no debug information.

The runner, not the repository, owns every operator fact: `CCID_TOOL_ROOT` names
the directory that holds the pinned tools as
`<root>/ccid/<revision>/<triple>/ccid` (`CCID_TOOL_TRIPLE` overrides the host
triple), and cache endpoints arrive through the runner environment. A missing tool fails the job; a check never installs a tool. The shim of a central (`render_schema` 2 and 3) workflow checks the sha256 of the binary against the channel entry before every run, a copy that is already on the runner included: a runner's own tool cache is a place other jobs can write, so a digest checked only at download proves nothing about the file that runs later. A cached copy whose digest differs from the channel entry — a release re-published under the same revision — is fetched again when the runner names a package base (`CCID_TOOL_URL`): downloaded to a temp file, verified against the channel digest and renamed over the stale copy atomically (`mv -f` replaces even a 0555 file; removing it first would open a window where a concurrent job fails its digest check), exactly as a first fetch; a fresh download that still mismatches is refused, and without a package base a mismatched copy is refused as before. The pipeline tools step carries the same re-fetch, and its previous body is declared alongside the shim's (see "Declared template transitions"), so a pipeline workflow rendered by the channel's release is accepted as transitional. An entry without a sha256 is refused. Both fetches of the step (the channel file, the tool) run `curl -q`: no `~/.curlrc`, a file every job of the runner can write, can fail the channel fetch over to the last copy of the channel or read the token.

The digest is only as good as the entry: when the forge does not answer, the entry comes from the runner's last copy of the channel, a file the jobs can write, and a job running at the same time under the same account is not covered (it could replace the file between the check and the start, and can read the other job's environment anyway). A runner that must exclude both keeps its tools in a root only it writes and gives each job its own account. Jobs of one
workflow must agree on `events`. Forgejo jobs take no refresh scope; a Forgejo job
that needs a read-only ssh key declares `fetch_keys` instead. Switching a job
from Crow removes the owned Crow adapter.

### Sibling repositories

A Forgejo job whose checks read other repositories (a family of packages that
verify each other) declares them in `siblings`: a key is a repository (`name`
in the job's own owner, or `owner/name`), a value is `main` (the default-branch
tip at run time) or an exact lowercase 40-hex commit. Before the checks, the
workflow fetches each one read-only with the same discipline as the checkout (once
through the runner's routing, which may send it to a local copy that lags a push
by seconds; if that does not serve it, once from the forge itself, never a wait) into
`<checkout>.siblings/<name>`, and exports `CCID_SIBLINGS_DIR` (that directory)
and `CCID_SIBLINGS_REVISIONS` (`name=sha,...`, the resolved commits). A pinned
commit that does not arrive fails the job. Because a `main` sibling moves
without the repository changing, a cached check that reads siblings lists
`CCID_SIBLINGS_REVISIONS` in `cache_env`. Non-Forgejo jobs take no
`siblings`.

### Read-only fetch keys and known_hosts

A Forgejo job whose build fetches a private Git dependency over ssh declares
the keys in `fetch_keys`:

```toml
known_hosts = [
  "[git.example.test]:2222 ssh-rsa AAAA...",
]

[jobs.verify]
scheduler = "forgejo"
checks = ["test"]
workflow = "ci"
command = ["ccid:run-declared-checks"]
fetch_keys = ["READ_KEY"]
```

Each name is an Actions organisation secret whose value is the base64 of an
OpenSSH **read-only deploy key**. Names are plain uppercase tokens (letters,
digits, underscore, following the plain-token rules) and must not start with
`CCID`, `GITHUB`, `FORGEJO` or `GITEA`. Render adds only the step environment
`CCID_FETCH_KEY_<NAME>: ${{ secrets.<NAME> }}` to the job that declared it.
`fetch_keys` is Forgejo-only: Argo and remote jobs refuse it, as do
`secrets` on Forgejo. Jobs without `fetch_keys` render byte-for-byte as
before. Pinned `render_schema = 1` has no `ccid job-run` shim and refuses
`fetch_keys`; use `render_schema` 2 or 3.

`known_hosts` is a top-level manifest array of public OpenSSH host key lines
(`host key-type base64-blob`, no newlines, e.g. `[git.example.test]:2222
ssh-rsa ...`). It is required and must be non-empty when any job declares
`fetch_keys`. Host keys are never accepted on first use: `job-run` writes them
beside the keys and sets `StrictHostKeyChecking=yes`, so an unknown or changed
host key fails the fetch.

Before the job's submodules are checked out and before the job command runs,
`ccid job-run` looks up every declared secret. A missing or empty secret (a
fork pull request has none, or the organisation secret is not configured)
fails before the command and names the secret. Otherwise it base64-decodes
each key once into a file of mode `0600` inside a fresh `0700` directory under
the job's temp directory (`RUNNER_TEMP` when set, else the platform temp
directory), writes `known_hosts` beside it (mode `0600`), and sets
`GIT_SSH_COMMAND` for the submodule checkout and the command to

```
ssh -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=<known_hosts> -i <key1> [-i <key2> ...]
```

with the paths shell-quoted. The keys also serve the submodule checkout:
`git submodule update` runs with the same `GIT_SSH_COMMAND`, so a private
submodule from another repository is declared in `.gitmodules` with its ssh
URL (for example `ssh://git@git.example.test:2222/owner/repo.git`) and is
fetched with the deploy key against the manifest's `known_hosts`. The job
token header stays for https submodule URLs, and the job command reuses the
same prepared key files. If `GIT_SSH_COMMAND` is already set, the job fails
with a clear message instead of overriding it. Every `CCID_FETCH_KEY_*`
variable is removed from the command's environment, and key material is never
printed: errors name only the secret. The decoded key file remains readable by
the job's own commands (a 0600 file in the job's temp directory) so the job can
use it; that is the accepted cost.

Cargo's default built-in Git transport ignores `GIT_SSH_COMMAND`. A Cargo
project that relies on `fetch_keys` must make Cargo use the `git` command line,
for example in `.cargo/config.toml`:

```toml
[net]
git-fetch-with-cli = true
```

or with `CARGO_NET_GIT_FETCH_WITH_CLI=true`.

## Two checks that run the same tests

`ccid render` and `ccid render --check` say, on standard error, when two checks of the manifest run the same tests:

```
ccid render: notice: checks default-features and test run the same tests (same packages, features, targets and toolchain); their declarations differ in actions, all_features
```

It is a notice, never a failure, and changes no rendered file. Without optional features, "all features" and "the default
features" are one and the same build. The line names the keys in which the two declarations differ; whether one of them
can go is the repository's to decide.

Read are `cargo` checks with the `test` action and `cargo test` commands of `commands` checks. Compared are the
packages, the features each gets, the targets, `--target`, the toolchain, the profile and the test filters and
arguments; Cargo itself names the packages and their features (`cargo metadata --no-deps --offline`, nothing is
resolved or built). A command with an option ccid does not read is left alone, and without Cargo nothing is said.

A coverage run is not counted: it builds another program (instrumented, for branches on nightly) and judges what a
plain run does not, while the plain run judges the code as it ships. Neither replaces the other.

## Crow is retired

`ccid render` refuses a job with `scheduler = "crow"`: Crow is retired, set `scheduler = "forgejo"`
(the default when the key is omitted). It also refuses `push_branches` on a non-Forgejo job and
`[push_consumer.*]` fan-out, whose push adapters were Crow workflows; there is no Forgejo equivalent
of `push_consumer` yet. Generated Crow adapters that earlier renders wrote are removed as obsolete;
hand-written ones are left alone. Argo jobs are untouched.

## Remote providers (retired)

`scheduler = "remote"` declared an external CI provider's own workflow in the repository's mirror, dispatched by a
host-side broker. That starts CI on a copy of the repository, which the operating model rules out (R6, R7), so the
scheduler is retired and the broker is gone. The Windows and macOS builds run on our own build VMs through the
`windows` and `macos` runner labels (R22).

- `render_schema = 3` refuses the scheduler ([surface.md](surface.md)).
- Schemas 1 and 2 still accept the declaration, as a transition (the shape follows [mirror-forges.md](mirror-forges.md)):
  `render` no longer records the job in `.ci/jobs.json` and no longer requires the provider workflow file, and says so on
  standard error; `render --check` accepts the declaration and an inventory that still records the job (the report lists
  `.ci/jobs.json` as `transitional`), and the next `render` writes the inventory without it. The manifest is the
  repository's own: its remote jobs, their provider workflow files and the checks that tested them are removed by hand,
  or replaced by a Forgejo job on the `windows` or `macos` label. The tolerance is dropped in a later release, once the
  fleet's manifests have moved.

ccid's own Windows coverage is a compile gate, not a leg: the check `windows-compile` of ccid's manifest cross-checks the
library, binary and tests for `x86_64-pc-windows-gnullvm` with `windows-experimental` on a `linux` runner (the standard
library for the target is in the runner's shared toolchain), so the code keeps building where outside contributors work
(R6, U2). Nothing runs on Windows; unix-only test code carries `cfg(unix)`.

## Mirror forges

`render` writes no file for the CI of a mirror forge (GitHub, GitLab, Bitbucket), at any schema: no CI runs on a
copy (operating model R6, R7). The release mirror, the pull-request and merge-request checks and the JSR publisher
that earlier releases rendered are retired; `render` removes them, and `render --check` names them at
`render_schema = 3` (schemas 1 and 2 accept their presence for now). See [mirror-forges.md](mirror-forges.md).

Repositories that declare an upstream in `ccvl-downstream.json` also get the dispatch-only
workflow `.forgejo/workflows/upstream-sync.yml`, which merges, checks and pushes every green
upstream commit and mirrors its release tags. See [upstream-sync.md](upstream-sync.md).
