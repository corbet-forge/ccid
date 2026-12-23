//! The machine's memory gate around ccid's own whole-flake Nix steps.
//!
//! srv and its archlxc container share one RAM pool; one whole-flake evaluation peaks at 7-17 GB, so
//! every such step starts through `cida admit run`, which admits it on the memory the machine has and
//! holds a seat in the machine's shared directory while it runs. The shell side is infra's
//! `tools/heavy-lock`; this is the same contract for ccid:
//!
//! - with `cida` on PATH the command runs as `cida admit run --class <class> --wait --floor-slots 1
//!   --tasks-max 0 -- <command>`: the wait is unlimited, a sole caller runs whatever it needs, no
//!   process limit is set, and a run inside an admitted run passes through (cida's own rule);
//! - a gated machine without `cida` runs nothing. Gated is one that declares a seat directory
//!   (`/etc/cida/shared-dir`) or still declares the old lock path (`/etc/corbet/heavy-lock-path`: it has
//!   not switched to the gate yet);
//! - a machine with neither has no shared memory to guard: the command runs as it is.
use std::{ffi::OsStr, path::Path};

/// The declarations of a gated machine (infra `lib/heavy-lock.nix`).
const DECLARATIONS: [&str; 2] = ["/etc/cida/shared-dir", "/etc/corbet/heavy-lock-path"];

/// `command` as the gate of this machine starts it (see the module doc).
pub fn gated(class: &str, command: Vec<String>) -> crate::Result<Vec<String>> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    gated_with(class, command, &path, &DECLARATIONS.map(Path::new))
}

fn gated_with(
    class: &str,
    command: Vec<String>,
    path: &OsStr,
    declarations: &[&Path],
) -> crate::Result<Vec<String>> {
    if !std::env::split_paths(path).any(|dir| dir.join("cida").is_file()) {
        if let Some(declaration) = declarations.iter().find(|d| d.exists()) {
            return Err(crate::failure(format!(
                "[memory-gate] {} declares a gated machine and there is no cida on PATH: not running {}",
                declaration.display(),
                command.join(" ")
            )));
        }
        return Ok(command);
    }
    let mut gate: Vec<String> = [
        "cida",
        "admit",
        "run",
        "--class",
        class,
        "--wait",
        "--floor-slots",
        "1",
        "--tasks-max",
        "0",
        "--",
    ]
    .map(str::to_owned)
    .to_vec();
    gate.extend(command);
    Ok(gate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command() -> Vec<String> {
        ["nix", "flake", "check"].map(str::to_owned).to_vec()
    }

    #[test]
    fn a_machine_with_cida_runs_the_command_under_the_gate() {
        let tmp = std::env::temp_dir().join(format!("ccid-gate-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("cida"), "").unwrap();
        let gated = gated_with("t", command(), tmp.as_os_str(), &[&tmp.join("absent")]).unwrap();
        assert_eq!(
            gated.join(" "),
            "cida admit run --class t --wait --floor-slots 1 --tasks-max 0 -- nix flake check"
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_gated_machine_without_cida_runs_nothing_and_an_ungated_one_runs_as_is() {
        let tmp = std::env::temp_dir().join(format!("ccid-gate-none-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let (absent, declared) = (tmp.join("absent"), tmp.join("declared"));
        std::fs::write(&declared, "/somewhere\n").unwrap();
        // either declaration alone gates the machine
        for declarations in [[&declared, &absent], [&absent, &declared]] {
            let refused = gated_with(
                "t",
                command(),
                tmp.as_os_str(),
                &declarations.map(|p| p.as_path()),
            );
            assert!(refused.unwrap_err().to_string().contains("no cida on PATH"));
        }
        let open = gated_with("t", command(), tmp.as_os_str(), &[&absent, &absent]).unwrap();
        assert_eq!(open, command());
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
