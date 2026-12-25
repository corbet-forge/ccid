# Declared native fixtures

A check whose tests need native inputs (an authenticated proof directory, a prebuilt worker binary, a
started service) declares them instead of building them by hand inside its command. ccid provides them in
the check environment and removes them afterwards.

```toml
[fixtures.proof]
setup    = ["bash", ".ci/fixture-proof.sh"]      # required
teardown = ["bash", ".ci/fixture-proof-down.sh"] # optional
env      = ["CBLC_PROOF_DIRECTORY", "CBLC_BB"]   # required, the names setup must export

[checks.coverage]
kind     = "commands"
fixtures = ["proof"]
commands = [["ccid", "coverage", "run"]]
```

## Lifetime

For each check that lists `fixtures`, in the order listed and only when the check actually runs (a cache
hit starts nothing):

1. ccid creates a private directory and runs `setup` in the repository root with
   `CCID_FIXTURE_DIR` (that directory) and `CCID_FIXTURE_ENV` (a file inside it), and with the variables
   the fixtures before it exported;
2. `setup` writes `NAME=VALUE` lines to `CCID_FIXTURE_ENV`: exactly the names of `env`, each once, with a
   non-empty value. A missing, repeated, empty or undeclared name stops the check before its commands;
3. the check's commands run with those variables added to their environment. For `ccid coverage run`
   called from the check, the fixture therefore lives for the one coverage run;
4. `teardown` runs in reverse order, with the variables of the fixture and of those before it, also when
   the check failed, was interrupted or reached its time limit; every teardown runs, the first failure
   is reported; the private directory is removed. In an undisturbed run a teardown has the rest of the
   time limit, and at least 60 seconds; after an interrupt or a passed limit it has 60 seconds from then.
   Each fixture's teardown has its own 60 seconds. A second signal ends the running teardown at once
   (on unix); one that follows the first within a second belongs to the same stop.

The variables are removed again before the next check, so a fixture reaches only the checks that list it.

## One command with fixtures: `ccid fixture-run`

```sh
ccid fixture-run [--repo DIR] [--manifest FILE] NAME... -- COMMAND [ARG...]
ccid fixture-run proof -- cargo test --locked one_test
```

Runs one command (a single test, for example) with the named fixtures around it, without a check. The
fixtures are started and stopped exactly as for a check: in the given order, stopped in reverse, also when
the command fails, when a later fixture does not start, and on `SIGINT`, `SIGTERM` or `SIGHUP` (the command
and everything it started, its process group, then gets `SIGTERM`, and `SIGKILL` ten seconds later). The
teardowns start when that group is gone; what a command leaves running is ended too, as for a check.
`setup` and `teardown` write to standard error, so standard output is the command's alone.
It runs supervised, as checks do: also a killed `ccid` still ends the command and stops the fixtures.

- The command runs in the repository root with the caller's environment plus the exported variables, and
  with standard input closed. Neither `[runtime]` nor anything else of a check is provisioned; wrap the call
  in `ccid runtime-run` where the fixtures or the command need it.
- The exit status is the command's (`128 + signal` when a signal ended it). Once `ccid` itself was
  interrupted it is `128 + signal` of the latest signal, also when the command caught it and exited with 0. An unknown name, a name given
  twice, two fixtures exporting the same variable, a missing command, and a fixture that does not start or
  stop are errors (status 2).
- `CI_TIMEOUT` bounds the fixtures' own commands, not the command run.
- Nothing is cached and no verdict is written. A contributed project's working copy is refused, as for
  `ccid check`. Unix only.

## Rules

- `env` names are uppercase `[A-Z_][A-Z0-9_]*`; `PATH`, `HOME`, `TMPDIR`, `RUSTC`, `CARGO`, `RUSTFLAGS`,
  `LD_*`, `CARGO_*`, `CI_*` and `CCID_*` are refused, so a fixture cannot change the toolchain.
- Two fixtures of one check may not export the same name. A check may not list a fixture twice or one
  that is not declared.
- The manifest bytes already key a check's result, so changing a fixture's definition re-keys every check
  that uses it; the values `setup` produces are private to the run and never keyed.
- A manifest with `[fixtures]` or `fixtures = [...]` is refused by a ccid release that predates the key.
