# Fleet re-render (`scripts/release-mirror-render`)

Runs `ccid render` of a chosen ccid release in every repository of a fleet and
pushes what changed, in paced batches. The name is historical: the first sweep
removed the CI files earlier releases wrote for mirror forges.

```
release-mirror-render plan  [--only GROUP/REPO]...                 # nothing written
release-mirror-render apply [--only GROUP/REPO]... [--limit 10] [--github-per-run 4]
release-mirror-render apply --full --rev <ccid revision> --verify-ci 45 [...]   # after a channel bump
release-mirror-render apply [--full ...] --remove-list FILE.tsv                  # also remove tracked files in the same commit
```

- It walks `$RMR_FORGE_ROOT/<group>/<repo>` clones that track `.ci/ccid.toml`,
  makes a temporary worktree of origin's default branch under `$RMR_WORKTREES`
  (the canonical clone is never touched; a transcrypt repository gets a fresh local
  clone instead), runs `ccid render` with `--ccid BIN`, commits signed and pushes.
  Without `--full` only the mirror files are kept.
- `--full` keeps every rendered file (shim, `check-shell.nix`, `jobs.json`, mirror
  files), runs `ccid render --check` before committing and names the channel
  release in the message: for repositories that follow the channel.
- `--remove-list` reads `GROUP/REPO<TAB>path` lines and `git rm`s each tracked path
  in the same sweep commit.
- `--verify-ci M` waits up to M minutes for the forge's combined status of each
  pushed commit; exit 3 when any is red.
- Repositories with a GitHub copy in the write gate's catalogue are paced
  (`--github-per-run`, `--github-per-hour`, state in `$RMR_STATE`). Repositories in
  `$RMR_QUEUED` are listed, never pushed. Archived repositories are skipped.
- Audit a single-branch clone with `git fetch origin <branch>` and `FETCH_HEAD`.

Settings (environment): `RMR_FORGE` (forge host), `RMR_FORGE_ROOT`,
`RMR_WORKTREES`, `RMR_STATE` (all required); `RMR_GATE_CATALOG` (the GitHub
write gate's catalogue JSON) is required for `apply`, which stops when it is not
a file, because without it no push would be paced (`plan` reads it when present);
`RMR_QUEUED` (space separated), `RMR_CCID` (default for `--ccid`) optional. The forge token
comes from `git credential fill` for `RMR_FORGE`.

A Python tool kept as it is; making it a `ccid` subcommand is a separate step.
