//! `ccid fixture-run <name>... -- <command>`: one command with declared fixtures around it, without a
//! check (`docs/fixtures.md`). The fixtures are started and stopped by [`crate::fixtures`], as for a
//! check; nothing is cached and no verdict is written.

use crate::job_run::exit_byte;
use crate::{failure, fixtures, Result, Runner, INTERRUPTED};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Start `names` in order, run `command` in the repository root, stop them in reverse. The exit is the
/// command's (`128 + signal` when a signal ended it), and `128 + signal` in every case once ccid itself
/// was interrupted. The handler that sets [`INTERRUPTED`] on a signal is the caller's to install before
/// this call.
pub fn run(repo: &Path, manifest: &Path, names: &[String], command: &[String]) -> Result<ExitCode> {
    crate::contributed::refuse_working_copy("fixture-run", repo)?;
    if command.is_empty() {
        return Err(failure("fixture-run needs a command after --"));
    }
    if names.is_empty() {
        return Err(failure("fixture-run needs a fixture name before --"));
    }
    let root = repo.canonicalize()?;
    let manifest = crate::load_manifest(&root, manifest)?.0;
    fixtures::validate_use(&manifest.fixtures, "fixture-run", names)?;
    let received = ccidl::runner::Received::register()?;
    let outcome = around(&root, &manifest.fixtures, names, command);
    match received.exit_code() {
        None => Ok(ExitCode::from(exit_byte(outcome?))),
        Some(code) => {
            if let Err(error) = outcome {
                eprintln!("ccid fixture-run: {error}");
            }
            Ok(ExitCode::from(code))
        }
    }
}

/// The command between the start and the stop of its fixtures; its status.
fn around(
    root: &Path,
    declared: &std::collections::BTreeMap<String, fixtures::Fixture>,
    names: &[String],
    command: &[String],
) -> Result<i32> {
    let (program, arguments) = command
        .split_first()
        .ok_or_else(|| failure("fixture-run needs a command after --"))?;
    let environment: crate::Environment = std::env::vars_os().collect();
    let timeout = Duration::from_secs(crate::budget(&environment)?.timeout);
    // Standard output belongs to the command.
    let runner =
        Runner::new(root.to_owned(), environment.clone(), timeout)?.with_stdout_to_stderr();
    let mut active = fixtures::start(&runner, declared, names, None)?;
    let mut child_environment = environment;
    active.apply(&mut child_environment);
    let end = if INTERRUPTED.load(Ordering::SeqCst) {
        Err(failure(
            "fixture-run interrupted before the command started",
        ))
    } else {
        let mut child = Command::new(program);
        child
            .args(arguments)
            .current_dir(root)
            .env_clear()
            .envs(&child_environment)
            .stdin(Stdio::null());
        ccidl::runner::status_in_group(child)
            .map_err(|error| failure(format!("cannot start {program}: {error}")))
    };
    let stopped = active.stop(&runner);
    let status = match end {
        Ok(status) => status,
        Err(error) => {
            if let Err(stop) = stopped {
                eprintln!("ccid fixture-run: {stop}");
            }
            return Err(error);
        }
    };
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    stopped.map_err(|error| failure(format!("{error} (the command exited with status {code})")))?;
    Ok(code)
}
