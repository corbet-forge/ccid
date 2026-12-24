//! One whole-flake evaluation can take many gigabytes. Such a step takes the machine's heavy-eval lock
//! first (heavy_lock.rs), where one is declared, and then starts through `cida admit run`, which admits
//! it on the memory the machine has and holds a seat in the machine's shared directory while it runs.
//! The lock is the net below the gate, so there are always the two, in this order:
//!
//! - the command runs as `cida admit run --class <class> --class-defaults <class>=<MiB> --wait
//!   --floor-slots 1 --tasks-max 0 -- <command>`: the wait is unlimited, a sole caller runs whatever it
//!   needs, no process limit is set, the figure counts until `cida` has measured the class, and a run
//!   inside an admitted run passes through (cida's own rule);
//! - a gate is declared by `CIDA_ADMIT_SHARED_DIR` or `/etc/cida/shared-dir`; with neither a
//!   declaration nor `cida` on PATH the command runs as it is, under the lock if there is one;
//! - where the gate does not start the command (no `cida`, a seat directory that is missing or cannot
//!   be written, any other refusal or failure of cida before the start), the command runs under the
//!   lock alone and says so; with a declared gate and no lock it does not run at all. A command that did
//!   start is never run a second time: its failure is its own.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

/// The file that names the seat directory of a gated machine.
const DECLARATION: &str = "/etc/cida/shared-dir";

/// What stands around one step.
pub struct Step<'a> {
    /// The kind of work, and its peak until `cida` has measured one.
    pub class: &'a str,
    pub peak_mib: u32,
    /// A lock serialises this step (heavy_lock.rs).
    pub locked: bool,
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
        None => std::fs::read_to_string(declaration)
            .ok()
            .map(|text| PathBuf::from(text.lines().next().unwrap_or("").trim())),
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
    gate.extend(command.iter().cloned());
    let ran = run(&gate);
    if started.exists() {
        return ran;
    }
    let why = missing(seats.as_deref(), cida, ran);
    if step.locked {
        println!(
            "::warning title=memory gate::the memory gate of this machine cannot be used, this step runs under the heavy lock alone: {}",
            why.replace('\n', " ")
        );
    } else if seats.is_some() {
        return Err(crate::failure(format!(
            "[memory-gate] not running: this machine declares a memory gate that cannot be used and no heavy lock is declared: {why}"
        )));
    }
    run(&command)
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

    #[test]
    fn a_machine_that_declares_no_gate_and_has_no_cida_runs_the_command_as_it_is() {
        assert_eq!(gated(None, false, false, WORK), (1, "work\n".into(), true));
    }
}
