//! `[coverage.wasm] runs`: several instrumented runs of the wasm tests in one private target
//! directory, then one report over all of them. A run whose data is missing from that report
//! would leave the gates judging less than was asked, so every run has to add a wasm profile of
//! its own and has to keep the profiles of the runs before it.

use super::{display, failure, variable, Config, Wasm, REPORTS};
use crate::{Environment, Result};
use ccidb::toolchain::wasm::test_runner_directory;
use ccidl::runner::status_in_group;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::Ordering,
    time::SystemTime,
};

/// The first bytes of a raw LLVM profile of a 32-bit program. A profile of the build host, which
/// is 64-bit, starts differently and is not taken for data of a wasm test.
const WASM_PROFILE: [u8; 8] = *b"\x81Rforpl\xff";

/// What leaves test code out of the reports.
const TEST_CODE: &str = r"/tests/|/tests\.rs$";

/// The flags every instrumented wasm build needs: the profiler runtime is the test program's own,
/// and no counter is dropped although only the capture reads it.
const RUSTFLAGS: &str =
    "-Zno-profiler-runtime -Clink-args=--no-gc-sections --cfg=owned_browser_coverage";

/// What tells whether a profile file has been touched.
type Profile = (u64, Option<SystemTime>);

/// The wasm profiles below `directory`.
fn profiles(directory: &Path, found: &mut BTreeMap<PathBuf, Profile>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            profiles(&path, found)?;
        } else if path.extension() == Some(OsStr::new("profraw")) {
            let mut head = [0; 8];
            if fs::File::open(&path)?.read_exact(&mut head).is_ok() && head == WASM_PROFILE {
                let data = entry.metadata()?;
                found.insert(path, (data.len(), data.modified().ok()));
            }
        }
    }
    Ok(())
}

fn refused(message: &str) -> Result<bool> {
    eprintln!("ccid coverage run: {message}");
    Ok(false)
}

/// The values the runs get unless the caller has set them, and, without a runner of the caller's
/// own, the test runner of `Cargo.lock` on `PATH`.
pub(super) fn prepare(root: &Path, own_runner: bool, environment: &mut Environment) -> Result<()> {
    for (name, value) in [
        ("WASM_BINDGEN_TEST_ONLY_WEB", "1"),
        ("WASM_BINDGEN_SPLIT_LINKED_MODULES", "1"),
        ("WASM_BINDGEN_TEST_TIMEOUT", "300"),
        ("CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS", RUSTFLAGS),
    ] {
        if variable(environment, name).is_none() {
            environment.insert(name.into(), value.into());
        }
    }
    if let Some(runner) = test_runner_directory(root, own_runner, environment)? {
        let rest = variable(environment, "PATH").unwrap_or_default();
        let path =
            std::env::join_paths(std::iter::once(runner).chain(std::env::split_paths(&rest)))
                .map_err(|error| failure(format!("cannot extend PATH: {error}")))?;
        environment.insert("PATH".into(), path);
    }
    Ok(())
}

/// Run one command of this stage in a process group of its own, which a signal ends as a whole;
/// `Ok(false)` after printing its failure.
fn execute(command: &[OsString], environment: &Environment, root: &Path) -> Result<bool> {
    let interrupted = || failure("ccid coverage run: interrupted");
    if crate::INTERRUPTED.load(Ordering::SeqCst) {
        return Err(interrupted());
    }
    let mut child = Command::new(&command[0]);
    child
        .args(&command[1..])
        .current_dir(root)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null());
    let status = status_in_group(child)
        .map_err(|error| failure(format!("cannot start {}: {error}", display(command))))?;
    if crate::INTERRUPTED.load(Ordering::SeqCst) {
        return Err(interrupted());
    }
    if status.success() {
        return Ok(true);
    }
    let code = status
        .code()
        .map_or_else(|| "signal".to_owned(), |code| code.to_string());
    eprintln!(
        "ccid coverage run: {} failed (exit {code})",
        display(command)
    );
    Ok(false)
}

/// Run every command and write the three reports over all of them into `out`; `Ok(false)` after
/// saying why there is no report.
pub(super) fn run(
    root: &Path,
    wasm: &Wasm,
    runs: &[Vec<String>],
    config: &Config,
    mut environment: Environment,
    out: &Path,
    parent: &Path,
) -> Result<bool> {
    let target = tempfile::Builder::new()
        .prefix("ccid-coverage-wasm-target-")
        .tempdir_in(parent)?;
    environment.insert(
        "CARGO_LLVM_COV_TARGET_DIR".into(),
        target.path().as_os_str().to_owned(),
    );
    let outcome = in_target(root, wasm, runs, config, &environment, out, target.path());
    target.close()?;
    outcome
}

fn in_target(
    root: &Path,
    wasm: &Wasm,
    runs: &[Vec<String>],
    config: &Config,
    environment: &Environment,
    out: &Path,
    target: &Path,
) -> Result<bool> {
    let mut kept = BTreeMap::new();
    for (index, run) in runs.iter().enumerate() {
        let number = index + 1;
        let argv: Vec<OsString> = run.iter().map(OsString::from).collect();
        eprintln!(
            "ccid coverage run: wasm run {number} of {}: {}",
            runs.len(),
            display(&argv)
        );
        if !execute(&argv, environment, root)? {
            return Ok(false);
        }
        let mut now = BTreeMap::new();
        profiles(target, &mut now)?;
        if kept.iter().any(|(path, data)| now.get(path) != Some(data)) {
            return refused(&format!(
                "wasm run {number} removed or replaced profiles of an earlier run; give a `cargo llvm-cov test` --no-report"
            ));
        }
        if now.len() == kept.len() {
            return refused(&format!(
                "wasm run {number} wrote no wasm profile into CARGO_LLVM_COV_TARGET_DIR: {}",
                display(&argv)
            ));
        }
        kept = now;
    }
    let ignored = match &wasm.ignore {
        Some(pattern) => format!("{TEST_CODE}|{pattern}"),
        None => TEST_CODE.to_owned(),
    };
    let cargo = variable(environment, "CARGO")
        .ok_or_else(|| failure("the nightly cargo is not in the environment"))?;
    for (kind, name) in ["--json", "--lcov", "--text"].into_iter().zip(REPORTS) {
        let mut command = vec![cargo.clone()];
        command.extend(
            [
                "llvm-cov",
                "report",
                "--locked",
                "--branch",
                "--target",
                "wasm32-unknown-unknown",
                "--ignore-filename-regex",
                &ignored,
            ]
            .map(OsString::from),
        );
        if kind == "--text" {
            command.extend(config.text.iter().map(OsString::from));
        }
        command.extend([kind, "--output-path"].map(OsString::from));
        command.push(out.join(name).into_os_string());
        if !execute(&command, environment, root)? {
            return Ok(false);
        }
    }
    let text = fs::read_to_string(out.join(REPORTS[0]))?;
    let export: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| failure(format!("the report over all wasm runs: {error}")))?;
    let files = export["data"].as_array().into_iter().flatten().any(|unit| {
        unit["files"]
            .as_array()
            .is_some_and(|files| !files.is_empty())
    });
    if !files {
        return refused("the report over all wasm runs names no file");
    }
    Ok(true)
}
