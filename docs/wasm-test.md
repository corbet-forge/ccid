# Tests for wasm: `ccid toolchain wasm-test`

```sh
ccid toolchain wasm-test [--in node|browser|both] [--timeout SECONDS] -- <cargo test arguments>
ccid toolchain wasm-test -- -p parser --test it
ccid toolchain wasm-test --in both -- -p parser
```

Runs `cargo test --locked --target wasm32-unknown-unknown <arguments>` in the current directory, which
holds the `Cargo.lock`. It takes the place of a repository's own script around these lines. Unix only.

## Where the tests run

| `--in` | Runs | Needs on `PATH` |
|---|---|---|
| `node` (default) | once; a test that asks for a browser (`run_in_browser`) still runs in Chrome | `node`; `chromium` and `chromedriver` for the tests that ask for them |
| `browser` | once, every test in headless Chrome (`WASM_BINDGEN_USE_BROWSER=1`) | `chromium`, `chromedriver` |
| `both` | in Node.js, then in Chrome; the first failure ends the run | all three |

No manifest needs `WASM_BINDGEN_USE_BROWSER`. When it is set and `--in` is `node`, the command refuses
instead of dropping the request.

The tools come from `[runtime] tools` (`nodejs_24`, `chromium`, `chromedriver`); nothing is installed
and a missing one is named, `cargo` before anything is fetched. The test runner is the
`wasm-bindgen-test-runner` of the `wasm-bindgen` version in `Cargo.lock`: the one on `PATH` when it has
exactly that version, else fetched and verified as by `ccid toolchain wasm-bindgen` and put first on
`PATH`. With a runner of the caller's own, nothing is fetched and the lock needs no `wasm-bindgen`.

## The environment of the tests

A value the caller has set wins.

| Variable | Set to |
|---|---|
| `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER` | `wasm-bindgen-test-runner`. A caller's own runner is respected (with it, `node` is not demanded) |
| `WASM_BINDGEN_TEST_TIMEOUT` | 300; `--timeout` overrides the caller's value too |
| `CHROME_BIN`, `CHROMEDRIVER` | `chromium` and `chromedriver` of `PATH` |
| `WASM_BINDGEN_TEST_WEBDRIVER_JSON` | a file that names `CHROME_BIN`, with `--no-sandbox` and `--disable-dev-shm-usage` |
| `CC_wasm32_unknown_unknown` | `clang` |
| `CARGO_INCREMENTAL` | `0` |

## Result

The exit status is cargo's. A run in which no test passed is a failure (status 1), also with the
caller's own runner and also when only ignored tests matched: the standard output must hold a
`test result: ok. N passed;` line with `N > 0`. With `both`, each run must. A `test result: FAILED.` line is
a failure too, also when the runner ends with 0.

`cargo` and everything it starts run in a process group of their own. On `SIGINT`, `SIGTERM` or
`SIGHUP` the whole group is ended (`SIGTERM`, ten seconds, `SIGKILL`) and the status is `128 + signal`.
It runs supervised, as checks do: also a killed `ccid` still ends that group.
Temporary files are made under `RUNNER_TEMP`, else `TMPDIR`.

