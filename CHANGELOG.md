# Changelog

## Unreleased

- A workflow whose jobs all declare `paths` filters its `pull_request` trigger by the same list as its `push` (a docs-only pull
  request used to start every workflow). A workflow that holds a gating job (`[verdict] jobs`, else `verify`) is never filtered on
  pull requests: its verdict is the check a proposal needs to land, and a required check that does not start blocks the proposal.
- The channels follow the release tool as it is: a job is rendered only for a channel the tool has a command for. Today that is the
  Homebrew tap and the Scoop bucket (`tap-<channel>`: `release tap <channel> --tap OWNER/NAME`, `[publish] homebrew_tap` /
  `scoop_tap`, the optional `homebrew_secret` / `scoop_secret` as `CIDR_TAP_TOKEN`). A program that goes to a channel the tool has no
  command for (every registry, JSR, Typst Universe, the AUR, Debian) is REFUSED at `ccid render`, naming the missing
  `release publish <channel>`: a job that can only fail at run time is never rendered.
- Compile-cache metrics: when the runner names a directory in `CCID_KACHE_METRICS_DIR`, ccid reads kache's `events.jsonl` from the
  job's scratch just before dropping it and writes one small JSON file there (checks, repository, commit, event counts by `result`,
  bytes), renamed into place; nothing is written and nothing fails without events. See `docs/kache-metrics.md`.
- Delivery is a job of the repository's own pipeline. A manifest with a `[deliver]` table (`secret`, `permit_repo`,
  `fetch_keys`, optional `deadline_secs`) and a `.ci/delivery.toml` renders `.forgejo/workflows/deliver.yml`: `build` (the
  repository's code, no credential), `release` (the files to the forge's generic package registry), `deliver-<target>`
  (the delivery tool, with no checkout, the sums of the same run, the one step that holds the provider token) and
  `rollback-<target>`. New subcommand `ccid step-run --fetch-key NAME --known-host LINE -- COMMAND`: the preparation
  `job-run` does for `fetch_keys` (`GIT_SSH_COMMAND`, key files, `CCID_FETCH_KEY_*` removed) for one command, with no
  checkout and no manifest. The channel may carry other tools as members (`tools.<name>`). `.ci/release.toml` and
  `.ci/delivery.toml` are data files of the `render_schema = 3` surface. See `docs/pipeline.md`.
- `ccid render` and `render --check` refuse a CACHED check that needs the ssh fetch of a job that declares `fetch_keys` (a cached
  check runs with only its declared environment and never gets `GIT_SSH_COMMAND`), naming the check and the ways out
  (`cache = false`, or `GIT_SSH_COMMAND` in `cache_env`), instead of failing at run time with "Host key verification failed".
  See `docs/rendering.md` for what is and is not detected.
- `[deliver]` takes an optional `package_secret`: the Actions secret of a token that can write generic packages, which the job
  token cannot (the forge answers 401). It replaces the job token in the steps that publish the release files and run the
  delivery tool. `docs/pipeline.md` says what the isolation rule is and is not (a branch can replace the workflow file).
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
- The release table names every channel. A program of `.ci/release.toml` has the forge release and the registry of its own kind (a
  `pypi` kind joins `crate` and `npm`); `channels = [...]` adds destinations. Each channel is one `publish-<channel>` job after
  `promote`, with its own secret in `[publish]` (`pypi_secret`, and the new optional `package_secret`) in one holder step, as a
  file. An Intel macOS platform is refused (the macos runner is Apple silicon).
- JSR is a channel. `registries = ["jsr"]` in `[release]` is accepted (declared like `aur`: nothing is packed for it), and
  `channels = ["jsr"]` of a library program renders `publish-jsr` with `[publish] jsr_secret`, the key handed to the release tool as
  a file. The old refusal came from the publisher host, where `deno publish` takes the token only as an argument, which a key never
  is allowed to be there.
- The channels `aur`, `typst` (libraries) and `deb` (binaries) render `publish-aur`, `publish-typst` and `publish-deb` with
  `[publish] aur_secret`, `typst_secret` and `deb_secret`, each in its own job and step, as a file.
- The Homebrew tap and the Scoop bucket are channels of a binary program, declared by its `[program.homebrew]` and
  `[program.scoop]` tables: `tap-homebrew` and `tap-scoop` jobs run `release tap <channel>` (the file is generated from the
  release's versions and checksums), with `[publish] homebrew_secret` and `scoop_secret`.
- Releases are jobs of the repository's pipeline. A manifest with a `[publish]` table (`read_secret`, `crates_secret`,
  `npm_secret`) and a `.ci/release.toml` renders `.forgejo/workflows/release.yml` (or `release-<program>.yml`): `preflight`,
  `build`, `upload`, one leg per declared OS on its own label, `promote` (stage, seal, promote) and one `publish-<registry>`
  job per destination, driving the release tool. The token is mapped only into the steps that are the tool's own code;
  the build, a leg's command and the seal run in steps without any. The tools of a pipeline are channel members
  (`tools.cidr`, `tools.cidd`); a tool's own variables (`CIDR_TOOL_ROOT`, ...) win over the `CCID_*` names, which are read for
  one release cycle more. `[publish]` and `[release]` are exclusive. Programs of kinds other than binary, crate and npm are
  left alone.
- The secret-isolation rule for the pipeline workflows. Every step carries a role (`code`, `fetch`, `holder`); `ccid render
  --check` fails a pipeline workflow in which a credential reaches a step that runs repository or dependency code, a
  fetching step gets a secret, a job holds a credential at job level, a holder is not one of our binaries, a delivery job
  has a checkout, a step traces its commands, or a checkout action keeps the credential. Steps that run repository code
  start by removing every variable named like a credential; the source is fetched with the token passed to one git
  command, so no credential is left in `.git`.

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
