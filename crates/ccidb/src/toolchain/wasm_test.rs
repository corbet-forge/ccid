//! `ccid toolchain wasm-test`: `cargo test` for `wasm32-unknown-unknown` with the test runner of
//! `Cargo.lock`, in Node.js, in Chrome or in both (`docs/wasm-test.md`). Nothing is skipped: a tool
//! that is missing and a run in which no test ran are failures.

use super::{
    temporary_base,
    wasm::{defaults, on_path, set_in, test_runner_directory},
};
use crate::{failure, Environment, Result};
use ccidl::runner::{status_in_group, Received};
use clap::ValueEnum;
use regex::Regex;
use serde_json::json;
use std::{
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};

/// What the test runner gives a test program; its own 20 seconds are short on a busy machine.
const DEFAULT_TIMEOUT_SECONDS: &str = "300";
const RUNNER: &str = "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER";
const BROWSER: &str = "WASM_BINDGEN_USE_BROWSER";
const TIMEOUT: &str = "WASM_BINDGEN_TEST_TIMEOUT";
const WEBDRIVER_JSON: &str = "WASM_BINDGEN_TEST_WEBDRIVER_JSON";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Place {
    /// Node.js; a test that asks for a browser still runs in Chrome.
    #[default]
    Node,
    /// Every test in headless Chrome.
    Browser,
    /// One run in Node.js, then one in Chrome.
    Both,
}

fn need(program: &str, package: &str, environment: &Environment) -> Result<PathBuf> {
    on_path(program, environment).ok_or_else(|| {
        failure(format!(
            "`{program}` is not on PATH; on a runner it comes from the repository's [runtime] tools (\"{package}\")"
        ))
    })
}

/// What the test summaries of one `cargo test` run say.
#[derive(Default)]
struct Summaries {
    /// The tests of the `ok` summaries.
    passed: AtomicU64,
    /// A summary says `FAILED`: a failure, whatever the runner's exit status.
    failed: AtomicBool,
}

impl Summaries {
    fn read(&self, line: &str, colour: &Regex, summary: &Regex) {
        let plain = colour.replace_all(line, "");
        let Some(found) = summary.captures(&plain) else {
            return;
        };
        if &found[1] == "ok" {
            let passed = found[2].parse().unwrap_or(0);
            self.passed.fetch_add(passed, Ordering::SeqCst);
        } else {
            self.failed.store(true, Ordering::SeqCst);
        }
    }
}

/// Run `cargo` with `arguments` in a process group of its own, pass its output on, and read the
/// test summaries.
fn cargo_test(
    cargo: &Path,
    repo: &Path,
    arguments: &[OsString],
    environment: &Environment,
) -> Result<(u8, Arc<Summaries>)> {
    let (reader, writer) = std::io::pipe()?;
    let mut command = Command::new(cargo);
    command
        .args(["test", "--locked", "--target", "wasm32-unknown-unknown"])
        .args(arguments)
        .current_dir(repo)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(writer);
    let summaries = Arc::new(Summaries::default());
    let (done, finished) = mpsc::channel();
    let counted = summaries.clone();
    thread::spawn(move || {
        let colour = Regex::new("\x1b\\[[0-9;]*m").expect("static pattern");
        let summary =
            Regex::new(r"test result: (ok|FAILED)\. (\d+) passed;").expect("static pattern");
        let mut lines = BufReader::new(reader);
        let mut own = std::io::stdout();
        let mut line = Vec::new();
        while lines
            .read_until(b'\n', &mut line)
            .is_ok_and(|read| read > 0)
        {
            // Read on when the own output is gone: cargo must not block.
            let _ = own.write_all(&line).and_then(|()| own.flush());
            let text = String::from_utf8_lossy(&line);
            counted.read(&text, &colour, &summary);
            line.clear();
        }
        let _ = done.send(());
    });
    let status = status_in_group(command)
        .map_err(|error| failure(format!("cannot start cargo: {error}")))?;
    // A process that left the group may hold the output open; what was read by then counts.
    let _ = finished.recv_timeout(Duration::from_secs(5));
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    Ok((u8::try_from(code).unwrap_or(1), summaries))
}

/// Run the tests of the repository in `repo`; the exit code is cargo's, and `128 + signal` once
/// ccid was interrupted. The handler that sets [`crate::INTERRUPTED`] is the caller's to install.
pub fn wasm_test(
    repo: &Path,
    place: Place,
    timeout: Option<u64>,
    arguments: &[OsString],
    environment: &Environment,
) -> Result<u8> {
    if place == Place::Node && set_in(environment, BROWSER).is_some() {
        return Err(failure(format!(
            "{BROWSER} is set, but the tests were asked to run in Node.js: say --in browser, or unset it"
        )));
    }
    let mut environment = environment.clone();
    let own_runner = set_in(&environment, RUNNER).is_some();
    // A caller's runner brings its own host for the tests; Node.js is what the upstream runner uses.
    if place != Place::Browser && !own_runner {
        need("node", "nodejs", &environment)?;
    }
    let cargo = need("cargo", "cargo", &environment)?;
    defaults(&mut environment);
    let chrome = match set_in(&environment, "CHROME_BIN") {
        Some(binary) => Some(PathBuf::from(binary)),
        None if place == Place::Node => None,
        None => Some(need("chromium", "chromium", &environment)?),
    };
    let driver = if let Some(driver) = set_in(&environment, "CHROMEDRIVER") {
        Some(PathBuf::from(driver))
    } else if place == Place::Node {
        on_path("chromedriver", &environment)
    } else {
        Some(need("chromedriver", "chromedriver", &environment)?)
    };

    let received = Received::register()?;
    if let Some(runner) = test_runner_directory(repo, own_runner, &environment)? {
        let path = std::env::join_paths(
            std::iter::once(runner).chain(
                set_in(&environment, "PATH")
                    .map(|path| std::env::split_paths(path).collect::<Vec<_>>())
                    .unwrap_or_default(),
            ),
        )?;
        environment.insert("PATH".into(), path);
    }
    if !own_runner {
        environment.insert(RUNNER.into(), "wasm-bindgen-test-runner".into());
    }
    if let Some(seconds) = timeout {
        environment.insert(TIMEOUT.into(), seconds.to_string().into());
    } else if set_in(&environment, TIMEOUT).is_none() {
        environment.insert(TIMEOUT.into(), DEFAULT_TIMEOUT_SECONDS.into());
    }
    if let Some(driver) = driver {
        environment.insert("CHROMEDRIVER".into(), driver.into_os_string());
    }
    // Chrome's driver looks for a browser only in the system's directories, so it is told.
    let mut capabilities = None;
    if let Some(chrome) = chrome {
        if set_in(&environment, WEBDRIVER_JSON).is_none() {
            let mut file = tempfile::NamedTempFile::new_in(temporary_base(&environment))?;
            let options = json!({"goog:chromeOptions": {
                "binary": chrome.to_string_lossy(),
                "args": ["--no-sandbox", "--disable-dev-shm-usage"],
            }});
            writeln!(file, "{options}")?;
            environment.insert(WEBDRIVER_JSON.into(), file.path().into());
            capabilities = Some(file);
        }
        environment.insert("CHROME_BIN".into(), chrome.into_os_string());
    }

    let places: &[(bool, &str)] = match place {
        Place::Node => &[(false, "in Node.js")],
        Place::Browser => &[(true, "in the browser")],
        Place::Both => &[(false, "in Node.js"), (true, "in the browser")],
    };
    // The supervised process hears of a signal to its supervisor through the flag alone.
    let interrupted = || {
        received.exit_code().or_else(|| {
            crate::INTERRUPTED
                .load(Ordering::SeqCst)
                .then_some(128 + 15)
        })
    };
    for (browser, name) in places {
        // Interrupted while the runner was fetched, or in the run before this one.
        if let Some(code) = interrupted() {
            return Ok(code);
        }
        if *browser {
            environment.insert(BROWSER.into(), "1".into());
        } else {
            environment.remove(OsStr::new(BROWSER));
        }
        let (code, summaries) = cargo_test(&cargo, repo, arguments, &environment)?;
        if let Some(code) = interrupted() {
            return Ok(code);
        }
        if code != 0 {
            return Ok(code);
        }
        if summaries.failed.load(Ordering::SeqCst) {
            return Err(failure(format!(
                "a test summary says FAILED {name}, although cargo ended with 0"
            )));
        }
        if summaries.passed.load(Ordering::SeqCst) == 0 {
            return Err(failure(format!(
                "no test ran {name}: the output has no test summary with a passed test"
            )));
        }
    }
    drop(capabilities);
    Ok(0)
}
