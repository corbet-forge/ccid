//! One whole-flake evaluation can take many gigabytes. Such a step takes the machine's heavy-eval lock
//! first (heavy_lock.rs), where one is declared, and then starts through `cida admit run`, which admits
//! it on the memory the machine has and holds a seat in the machine's shared directory while it runs.
//! The lock is the net below the gate, so there are always the two, in this order:
//!
//! - the command runs as `cida admit run --class <class> --class-defaults <class>=<MiB> --wait
//!   --floor-slots 1 --tasks-max 0 -- <command>`: the wait is unlimited, a sole caller runs whatever it
//!   needs, no process limit is set, the figure counts until `cida` has measured the class, and a run
//!   inside an admitted run passes through (cida's own rule). A step that holds the lock adds
//!   `--wait-timeout-s`, half of the time it has left and never more than `cida`'s own, so that the run under
//!   the lock alone still fits: it does not hold the lock for ever against a caller that cannot go on;
//! - a gate is declared by `CIDA_ADMIT_SHARED_DIR` or `/etc/cida/shared-dir`; with neither a
//!   declaration nor `cida` on PATH the command runs as it is, under the lock if there is one;
//! - where the gate does not start the command (no `cida`, a seat directory that is missing or cannot
//!   be written, any other refusal or failure of cida before the start), the command runs under the
//!   lock alone and says so; with a declared gate and no lock it does not run at all. A command that did
//!   start is never run a second time: its failure is its own. A declaration that is there but cannot
//!   be read, or names no absolute path, is a gate that cannot be used.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

/// The file that names the seat directory of a gated machine.
pub(crate) const DECLARATION: &str = "/etc/cida/shared-dir";

/// The longest a step that holds the lock waits for the gate: the time `cida` itself waits for a booked
/// `nix` command (`DEFAULT_WAIT_TIMEOUT_S` in its `admit/nix.rs`).
const LOCKED_WAIT_SECONDS: u64 = 2700;

/// How long a step that holds the lock waits for the gate before it runs under the lock alone: half of
/// what it has left, so that it can still run afterwards; never 0.
fn locked_wait(left: Duration) -> u64 {
    (left.as_secs() / 2).clamp(1, LOCKED_WAIT_SECONDS)
}

/// What stands around one step.
pub struct Step<'a> {
    /// The kind of work, and its peak until `cida` has measured one.
    pub class: &'a str,
    pub peak_mib: u32,
    /// A lock serialises this step (heavy_lock.rs).
    pub locked: bool,
    /// The time until the step's own deadline.
    pub left: Duration,
    /// The PATH the command runs with, and the `CIDA_ADMIT_SHARED_DIR` it sees.
    pub path: &'a OsStr,
    pub shared_dir: Option<&'a OsStr>,
}

/// Run `command` through the gate of this machine (see the module doc); `run` runs a command.
pub fn run(
    step: &Step,
    command: Vec<String>,
    run: &mut dyn FnMut(&[String]) -> crate::Result<()>,
) -> crate::Result<()> {
    run_with(step, command, Path::new(DECLARATION), run)
}

/// What is missing for the gate, as far as it can be seen from here.
fn missing(seats: Option<&Path>, cida: bool, ran: crate::Result<()>) -> String {
    if !cida {
        return "there is no cida on PATH".into();
    }
    if let Some(seats) = seats {
        if tempfile::Builder::new().tempfile_in(seats).is_err() {
            return format!(
                "the seat directory {} is missing or cannot be written (a job user needs the group that owns it)",
                seats.display()
            );
        }
    }
    match ran {
        Err(error) => format!("cida did not start the command: {error}"),
        Ok(()) => "cida ended without starting the command".into(),
    }
}

fn run_with(
    step: &Step,
    command: Vec<String>,
    declaration: &Path,
    run: &mut dyn FnMut(&[String]) -> crate::Result<()>,
) -> crate::Result<()> {
    let seats = match step.shared_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => match declared_in(declaration) {
            Ok(seats) => seats,
            Err(why) => return without_gate(step, true, &why, &command, run),
        },
    };
    let cida = std::env::split_paths(step.path).any(|dir| dir.join("cida").is_file());
    if seats.is_none() && !cida {
        return run(&command);
    }
    // The command leaves this file as the first thing it does: without it, the gate never started it.
    let marker = tempfile::tempdir()?;
    let started = marker.path().join("started");
    let file = started
        .to_str()
        .ok_or_else(|| crate::failure("The temporary directory is not UTF-8"))?;
    let mut gate: Vec<String> = [
        "cida",
        "admit",
        "run",
        "--class",
        step.class,
        "--class-defaults",
        &format!("{}={}", step.class, step.peak_mib),
        "--wait",
        "--floor-slots",
        "1",
        "--tasks-max",
        "0",
        "--",
        "sh",
        "-c",
        r#": >"$0"; exec "$@""#,
        file,
    ]
    .map(str::to_owned)
    .to_vec();
    let wait = locked_wait(step.left);
    if step.locked {
        let end = gate.iter().position(|a| a == "--").unwrap_or(gate.len());
        gate.splice(end..end, ["--wait-timeout-s".to_owned(), wait.to_string()]);
    }
    gate.extend(command.iter().cloned());
    let asked = std::time::Instant::now();
    let ran = run(&gate);
    // What cannot be looked at counts as started, so nothing runs twice; it is no success either.
    match started.try_exists() {
        Ok(true) => return ran,
        Ok(false) => {}
        Err(error) => {
            return ran.and(Err(crate::failure(format!(
                "[memory-gate] cannot tell whether the command started: {error}"
            ))))
        }
    }
    let why = match waited_out(step, asked.elapsed(), wait, ran.is_err()) {
        Some(why) if cida => why,
        _ => missing(seats.as_deref(), cida, ran),
    };
    without_gate(step, seats.is_some(), &why, &command, run)
}

/// The reason where the gate gave up waiting: it failed, and not before the time a locked step gives it.
fn waited_out(step: &Step, waited: Duration, wait: u64, failed: bool) -> Option<String> {
    // cida counts in whole seconds of the clock: it may give up up to one second early
    (step.locked && failed && waited + Duration::from_secs(1) >= Duration::from_secs(wait)).then(
        || {
            format!(
                "waited {} seconds for memory and was not admitted",
                waited.as_secs()
            )
        },
    )
}

/// The seat directory the declaration names; none where there is no such file. A link to nothing is a file.
pub(crate) fn declared_in(declaration: &Path) -> Result<Option<PathBuf>, String> {
    let text = match std::fs::read_to_string(declaration) {
        Ok(text) => text,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && declaration.symlink_metadata().is_err() =>
        {
            return Ok(None)
        }
        Err(error) => return Err(format!("cannot read {}: {error}", declaration.display())),
    };
    let seats = PathBuf::from(text.lines().next().unwrap_or("").trim());
    if !seats.has_root() {
        return Err(format!(
            "{} names no directory by an absolute path",
            declaration.display()
        ));
    }
    Ok(Some(seats))
}

/// The command where the gate did not start it: under the lock, or as it is on a machine that declares
/// no gate, saying so; with a declared gate and no lock not at all.
fn without_gate(
    step: &Step,
    declared: bool,
    why: &str,
    command: &[String],
    run: &mut dyn FnMut(&[String]) -> crate::Result<()>,
) -> crate::Result<()> {
    if declared && !step.locked {
        return Err(crate::failure(format!(
            "[memory-gate] not running: this machine declares a memory gate that cannot be used and no heavy lock is held: {why}"
        )));
    }
    let how = if step.locked {
        "under the heavy lock alone"
    } else {
        "as it is"
    };
    println!(
        "::warning title=memory gate::the memory gate of this machine did not start this step, it runs {how}: {}",
        why.replace('\n', " ")
    );
    run(command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn program(path: &Path, script: &str) {
        let made = Command::new("sh")
            .args(["-c", "printf '%s' \"$1\" >\"$0\" && chmod 755 \"$0\""])
            .arg(path)
            .arg(script)
            .status()
            .unwrap();
        assert!(made.success());
    }

    /// Run `command` with the given `cida` (none: no file), with or without a declared gate and a
    /// lock; how often something was started, what the work wrote, and whether it succeeded.
    fn gated(
        cida: Option<&str>,
        declared: bool,
        locked: bool,
        command: &str,
    ) -> (usize, String, bool) {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        if let Some(script) = cida {
            program(&tmp.path().join("cida"), script);
        }
        let declaration = tmp.path().join("shared-dir");
        if declared {
            std::fs::write(&declaration, format!("{}\n", tmp.path().display())).unwrap();
        }
        let path = format!("{}:/usr/bin:/bin", tmp.path().display());
        // a machine's real cida must not be found where the test has none
        let path_seen = if cida.is_some() {
            path.clone()
        } else {
            tmp.path().display().to_string()
        };
        let mut runs = 0;
        let ran = run_with(
            &Step {
                class: "t",
                peak_mib: 7,
                locked,
                left: Duration::from_secs(10_000),
                path: path_seen.as_ref(),
                shared_dir: None,
            },
            ["sh", "-c", command, out.to_str().unwrap()]
                .map(str::to_owned)
                .to_vec(),
            &declaration,
            &mut |argv| {
                runs += 1;
                if argv[0] == "cida" && cida.is_none() {
                    return Err(crate::failure("cida is not on PATH"));
                }
                let status = Command::new(&argv[0])
                    .args(&argv[1..])
                    .env("PATH", &path)
                    .status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(crate::failure(format!("{status}")))
                }
            },
        );
        let out = std::fs::read_to_string(out).unwrap_or_default();
        (runs, out, ran.is_ok())
    }

    const PASSES: &str = "#!/bin/sh\ncase \"$*\" in *'--class t --class-defaults t=7 --wait --floor-slots 1 --tasks-max 0 --'*) ;; *) exit 2 ;; esac\nwhile [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n";
    const WORK: &str = "echo work >>\"$0\"";

    #[test]
    fn a_usable_gate_runs_the_command_once() {
        for locked in [false, true] {
            let got = gated(Some(PASSES), true, locked, WORK);
            assert_eq!(got, (1, "work\n".into(), true), "locked {locked}");
        }
    }

    #[test]
    fn a_command_that_started_and_failed_is_not_run_again() {
        for locked in [false, true] {
            let got = gated(Some(PASSES), true, locked, "echo work >>\"$0\"; exit 3");
            assert_eq!(got, (1, "work\n".into(), false), "locked {locked}");
        }
    }

    #[test]
    fn an_unusable_gate_leaves_the_lock_or_runs_nothing() {
        for (fault, cida) in [
            ("no cida", None),
            ("refuses", Some("#!/bin/sh\nexit 3\n")),
            ("fails", Some("#!/bin/sh\nexit 1\n")),
            ("succeeds and runs nothing", Some("#!/bin/sh\nexit 0\n")),
        ] {
            assert_eq!(
                gated(cida, true, true, WORK),
                (2, "work\n".into(), true),
                "{fault}"
            );
            assert_eq!(
                gated(cida, true, false, WORK),
                (1, String::new(), false),
                "{fault}"
            );
        }
    }

    /// Run through a gate that is declared by `declaration` or not at all; how often something was
    /// started and what came back. `gate` stands for what `cida` does with the start mark.
    fn starts(
        declaration: &Path,
        path: &Path,
        locked: bool,
        gate: &dyn Fn(&Path),
    ) -> (usize, bool) {
        let mut runs = 0;
        let ran = run_with(
            &Step {
                class: "t",
                peak_mib: 7,
                locked,
                left: Duration::from_secs(10_000),
                path: path.as_os_str(),
                shared_dir: None,
            },
            vec!["work".to_owned()],
            declaration,
            &mut |argv| {
                runs += 1;
                if argv[0] == "cida" {
                    let script = argv.iter().position(|a| a == "-c").unwrap();
                    gate(Path::new(&argv[script + 2]));
                }
                Ok(())
            },
        );
        (runs, ran.is_ok())
    }

    #[test]
    fn a_declaration_that_cannot_be_used_is_not_taken_for_none() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("empty");
        std::fs::write(&empty, "\n").unwrap();
        // a directory cannot be read as a file, whoever asks
        for declaration in [tmp.path(), &empty] {
            let none = |_: &Path| panic!("the gate was asked");
            assert_eq!(starts(declaration, tmp.path(), true, &none), (1, true));
            assert_eq!(starts(declaration, tmp.path(), false, &none), (0, false));
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_declaration_that_is_a_broken_link_is_not_taken_for_none() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("shared-dir");
        std::os::unix::fs::symlink(tmp.path().join("gone"), &link).unwrap();
        let none = |_: &Path| panic!("the gate was asked");
        assert_eq!(starts(&link, tmp.path(), true, &none), (1, true));
        assert_eq!(starts(&link, tmp.path(), false, &none), (0, false));
    }

    #[test]
    fn a_start_mark_that_cannot_be_looked_at_is_neither_run_again_nor_a_success() {
        let tmp = tempfile::tempdir().unwrap();
        program(&tmp.path().join("cida"), "");
        // a file where the mark's directory was: looking for the mark then fails, it is not "absent"
        let broken = |mark: &Path| {
            let dir = mark.parent().unwrap();
            std::fs::remove_dir(dir).unwrap();
            std::fs::write(dir, "").unwrap();
        };
        let declaration = tmp.path().join("none");
        for locked in [false, true] {
            assert_eq!(
                starts(&declaration, tmp.path(), locked, &broken),
                (1, false)
            );
        }
    }

    #[test]
    fn a_step_that_holds_the_lock_bounds_its_wait_and_then_runs_once() {
        // a `cida` that gives up, as it does when the time is over, and only when it was given a time
        let gives_up = "#!/bin/sh\ncase \"$*\" in *'--tasks-max 0 --wait-timeout-s 2700 -- sh -c'*) exit 3 ;; *'--wait-timeout-s'*) exit 9 ;; esac\nwhile [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n";
        assert_eq!(
            gated(Some(gives_up), true, true, WORK),
            (2, "work\n".into(), true)
        );
        // without a lock no time is given: the gate starts the work itself
        assert_eq!(
            gated(Some(gives_up), true, false, WORK),
            (1, "work\n".into(), true)
        );
    }

    #[test]
    fn the_warning_names_the_wait_only_where_the_time_ran_out() {
        let step = |locked| Step {
            class: "t",
            peak_mib: 7,
            locked,
            left: Duration::ZERO,
            path: OsStr::new(""),
            shared_dir: None,
        };
        let long = Duration::from_secs(2700);
        assert_eq!(
            waited_out(&step(true), long, 2700, true).as_deref(),
            Some("waited 2700 seconds for memory and was not admitted")
        );
        // the clock of cida may give up a second early
        assert!(waited_out(&step(true), Duration::from_secs(2699), 2700, true).is_some());
        for (locked, waited, failed) in [
            (true, Duration::from_secs(1), true),
            (true, long, false),
            (false, long, true),
        ] {
            assert_eq!(waited_out(&step(locked), waited, 2700, failed), None);
        }
    }

    #[test]
    fn a_locked_step_waits_for_half_of_what_it_has_left_and_never_for_nothing() {
        for (left, wait) in [(10_000, 2700), (2680, 1340), (100, 50), (1, 1), (0, 1)] {
            assert_eq!(locked_wait(Duration::from_secs(left)), wait, "{left}");
        }
    }

    #[test]
    fn a_failing_gate_that_nothing_declares_leaves_the_command_as_it_is() {
        let got = gated(Some("#!/bin/sh\nexit 3\n"), false, false, WORK);
        assert_eq!(got, (2, "work\n".into(), true));
    }

    #[test]
    fn a_machine_that_declares_no_gate_and_has_no_cida_runs_the_command_as_it_is() {
        assert_eq!(gated(None, false, false, WORK), (1, "work\n".into(), true));
    }
}
