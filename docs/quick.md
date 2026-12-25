# What needs no build (`ccid check --quick`)

A formatting error that only the last job sees costs the whole pipeline. `ccid check --quick` runs, before anything
is compiled, the parts of the declared checks that need no build.

```sh
ccid check --quick                    # every declared check, in the order of the manifest
ccid check --quick --check test,lint  # these checks, in this order
ccid check --quick --plan             # say what would run and what is left out
```

What is quick is decided by what a check declares, never by how long something took.

| Kind of check | Taken | Why |
|---|---|---|
| `cargo` | the `fmt` action | formatting reads the sources; `check`, `clippy`, `test` and `build` compile |
| `commands` | each command of the list below | the program and subcommand say what it does |
| `javascript` | nothing | a script name does not say what it builds |
| `nix` | nothing | evaluating a flake can build |
| `pack`, `ccmp` | nothing | builds of the release run |

A command of a `commands` check is quick when it is one of these:

| Command | Condition |
|---|---|
| `cargo fmt`, `rustfmt` | with `--check`; without it they rewrite the sources |
| `cargo deny` | `check` (advisories, licences, bans, sources) |
| `ccid first-party`, `ccid portable-paths`, `ccid content-pins` | |
| `ccid render` | with `--check` |
| `ccid advisories`, `ccid first-party --metadata` | only when no earlier command of the check was left out: they read a file such a command may write |
| `bash -c`, `sh -c` | the script is only quick commands, one per line or joined by `&&` or `;`, with no pipe, redirection, variable, substitution or `cd` |

The standard [`portable-paths`](portable-paths.md) check that ccid adds itself is taken whole.

A package outside the workspace is reached when a check declares its formatting, for example
`["cargo", "fmt", "--manifest-path", "tools/x/Cargo.toml", "--check"]` or `["rustfmt", "--check", ...]`: `cargo fmt --all`
of a `cargo` check covers the workspace only.

## What it reports

Every command of the taken parts runs, also after a failure. The events are `quick-left-out` (a part and why),
`quick-check`, `quick-check-success` and `quick-summary` (`ran`, `failed`, `left_out`). The exit status is that of
the first command that failed (2 when a check failed without one, for example without [fleet data](fleet.md)).
A selection in which nothing is quick is an error.

A quick run is not evidence: it emits no `check-success`, reads and writes no cached result or verdict, takes no
target lock, starts no fixtures and does not float first-party dependencies. It judges the committed locks.

## Order

A job runs its checks in the order of its `checks` list, one after the other, and stops at the first failure; the
standard `portable-paths` check is appended. Without `--check`, `--quick` follows the order in which the manifest
writes the checks.
