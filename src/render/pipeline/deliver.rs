//! `.forgejo/workflows/deliver.yml`: the delivery of the repository's Worker programs.
//!
//! ```text
//! push to main:   build (no credential) -> deliver-<target> (starts the host unit)
//! dispatch:       rollback-<target>      (starts the host unit with the rollback request)
//! ```
//!
//! * `build` runs the repository's code (the release tool's `worker build`) in a job that holds no credential. It checks that the
//!   release builds and hands the bundle and its `SHA256SUMS` over as artifacts of the run.
//! * `deliver-<target>` and `rollback-<target>` hold nothing: their one step writes a request file and starts the HOST UNIT
//!   (`<unit>@<instance>.service`, by default `delivery`). The unit holds the provider's token as a systemd credential, reads the
//!   permit, builds and publishes the release itself without that credential, runs the delivery tool, and checks every gate again:
//!   the signed commit on main, the permit, the sums. A branch of the repository can start the unit and nothing else; what the
//!   unit does is decided by files it reads from the forge. The unit is not deployed by ccid.
//!
//! The request (one small file, `$CCID_DELIVERY_REQUEST_DIR` or `$HOME/requests/delivery`, named after the instance) is
//! `REPO=<owner/name>`, `TARGET=<target>`, `RUN=<run id>-<attempt>` and, for a rollback, `ROLLBACK_TO=<version id>`. The instance is
//! `<commit>.<target>` for a delivery and `<commit>.<target>.rollback-<run id>` for a rollback.

use super::decl::{Kind, Program, Target};
use super::steps::{source_step, strip_credentials, upload, PUSH_MAIN};
use super::yaml::{self, Job, Role, Step, Workflow};
use super::{quote, tools_step, Deliver, RUNNER};
use crate::{failure, Result};
use std::collections::BTreeSet;

pub(super) const WORKFLOW: &str = ".forgejo/workflows/deliver.yml";

/// The command that starts a unit: the one the build host's own hand-off uses (the runner may start exactly the templates it names).
pub(super) const SYSTEMCTL: &str = "/run/current-system/sw/bin/systemctl";

fn artifact(program: &str) -> String {
    format!("release-{program}")
}

fn sums_artifact(program: &str) -> String {
    format!("release-sums-{program}")
}

/// The build job: the repository's code runs here and nothing here holds a credential.
fn build_job(programs: &[&str]) -> Job {
    let mut job = Job::new("build", RUNNER);
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![("contents".into(), "read".into())];
    job.steps.push(tools_step(&["cidr"], RUNNER));
    job.steps.push(source_step());
    for program in programs {
        let out = format!("$RUNNER_TEMP/release/{program}");
        job.steps.push(Step::run(
            &format!("Build {program}"),
            Role::Code,
            strip_credentials(&format!(
                "exec \"$CIDR_BIN\" worker build --repo-root . --program {} --commit \"$GITHUB_SHA\" --out \"{out}\"",
                quote(program)
            )),
        ));
        job.steps.push(upload(
            &format!("Hand over the {program} release"),
            &artifact(program),
            &format!("${{{{ runner.temp }}}}/release/{program}"),
        ));
        job.steps.push(upload(
            &format!("Hand over the {program} sums"),
            &sums_artifact(program),
            &format!("${{{{ runner.temp }}}}/release/{program}/SHA256SUMS"),
        ));
    }
    job
}

/// The one step of a delivery or rollback job: write the request, start the unit, return. The unit queues its own runs.
fn handoff_step(name: &str, unit: &str, target: &str, rollback: bool) -> Step {
    let instance = if rollback {
        format!("$GITHUB_SHA.{target}.rollback-${{GITHUB_RUN_ID:?}}")
    } else {
        format!("$GITHUB_SHA.{target}")
    };
    let rollback_line = if rollback { "ROLLBACK_TO=%s\\n" } else { "" };
    let rollback_arg = if rollback {
        " \"$ROLLBACK_VERSION\""
    } else {
        ""
    };
    let check = if rollback {
        "case \"${ROLLBACK_VERSION:?}\" in *[!A-Za-z0-9._-]*) echo \"version: letters, digits, . _ - only\" >&2; exit 2 ;; esac\n"
    } else {
        ""
    };
    let step = Step::run(
        name,
        Role::Handoff,
        format!(
            "set -eu\n\
             {check}\
             # The host declares the request directory once; it lies in the runner's state directory, the HOME of the job.\n\
             dir=\"${{CCID_DELIVERY_REQUEST_DIR:-$HOME/requests/delivery}}\"\n\
             instance=\"{instance}\"\n\
             printf 'REPO=%s\\nTARGET=%s\\nRUN=%s-%s\\n{rollback_line}' \"$GITHUB_REPOSITORY\" {} \"${{GITHUB_RUN_ID:?}}\" \"${{GITHUB_RUN_ATTEMPT:?}}\"{rollback_arg} > \"$dir/.$instance.tmp\"\n\
             mv -f \"$dir/.$instance.tmp\" \"$dir/$instance\"\n\
             # --no-block: the job only starts the unit, which holds the provider's token, checks every gate itself and queues its own runs.\n\
             {SYSTEMCTL} start --no-block \"{unit}@$instance.service\"\n\
             echo \"started {unit}@$instance; its outcome is the commit status delivery/{target}\"\n",
            quote(target)
        ),
    );
    if rollback {
        step.env("ROLLBACK_VERSION", "${{ inputs.version }}")
    } else {
        step
    }
}

fn deliver_job(config: &Deliver, target: &Target) -> Job {
    let mut job = Job::new(&format!("deliver-{}", target.name), RUNNER);
    job.needs = vec!["build".into()];
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![("contents".into(), "read".into())];
    job.timeout_minutes = Some(5);
    job.concurrency = Some((format!("deliver-{}", target.name), false));
    job.steps.push(handoff_step(
        &format!("Hand {} to the delivery unit", target.name),
        &config.unit,
        &target.name,
        false,
    ));
    job
}

fn rollback_job(config: &Deliver, target: &Target) -> Job {
    let mut job = Job::new(&format!("rollback-{}", target.name), RUNNER);
    job.condition = Some(format!(
        "${{{{ github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main' && inputs.target == '{}' }}}}",
        target.name
    ));
    job.permissions = vec![("contents".into(), "read".into())];
    job.timeout_minutes = Some(5);
    job.concurrency = Some((format!("deliver-{}", target.name), false));
    job.steps.push(handoff_step(
        &format!("Hand the rollback of {} to the delivery unit", target.name),
        &config.unit,
        &target.name,
        true,
    ));
    job
}

/// The workflow for the targets of `.ci/delivery.toml`.
pub(super) fn render(
    marker: &str,
    config: &Deliver,
    targets: &[Target],
    programs: &[Program],
) -> Result<String> {
    config.validate()?;
    if targets.is_empty() {
        return Err(failure(format!(
            "{} declares no target",
            super::decl::DELIVERY_FILE
        )));
    }
    let mut used: BTreeSet<&str> = BTreeSet::new();
    for target in targets {
        match programs
            .iter()
            .find(|program| program.name == target.program)
        {
            Some(program) if program.kind == Kind::Worker => {
                used.insert(target.program.as_str());
            }
            Some(_) => {
                return Err(failure(format!(
                    "{}: target {} delivers program {}, which is not a worker in {}",
                    super::decl::DELIVERY_FILE,
                    target.name,
                    target.program,
                    super::decl::RELEASE_FILE
                )))
            }
            None => {
                return Err(failure(format!(
                    "{}: target {} delivers program {}, which {} does not declare",
                    super::decl::DELIVERY_FILE,
                    target.name,
                    target.program,
                    super::decl::RELEASE_FILE
                )))
            }
        }
    }
    let used: Vec<&str> = used.into_iter().collect();
    let mut jobs = vec![build_job(&used)];
    for target in targets {
        jobs.push(deliver_job(config, target));
    }
    for target in targets {
        jobs.push(rollback_job(config, target));
    }
    let workflow = Workflow {
        comments: vec![
            "Delivery of this repository's Worker programs (.ci/delivery.toml).".into(),
            "Push to main: `build` runs the repository's code and holds no credential; `deliver-<target>` holds nothing either:".into(),
            format!("it only starts the host unit `{}@<commit>.<target>`, which holds the provider's token and checks every gate itself.", config.unit),
            "Dispatch on main: `rollback-<target>` starts the same unit with a rollback request.".into(),
        ],
        name: "deliver".into(),
        on: vec![
            "  push:".into(),
            "    branches:".into(),
            "      - main".into(),
            "  workflow_dispatch:".into(),
            "    inputs:".into(),
            "      target:".into(),
            "        description: The target to roll back (rollback only)".into(),
            "        required: false".into(),
            "      version:".into(),
            "        description: The version id to roll the target back to (rollback only)".into(),
            "        required: false".into(),
        ],
        concurrency: None,
        jobs,
    };
    Ok(yaml::emit(marker, &workflow))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_request_names_the_instance_after_the_commit_and_the_target() {
        let step = handoff_step("x", "delivery", "site", false);
        let text = step.run.unwrap();
        assert!(text.contains("instance=\"$GITHUB_SHA.site\""), "{text}");
        assert!(text.contains(&format!(
            "{SYSTEMCTL} start --no-block \"delivery@$instance.service\""
        )));
        assert!(!text.contains("ROLLBACK_TO"));
        let step = handoff_step("x", "delivery", "site", true);
        let text = step.run.unwrap();
        assert!(
            text.contains("$GITHUB_SHA.site.rollback-${GITHUB_RUN_ID:?}"),
            "{text}"
        );
        assert!(text.contains("ROLLBACK_TO=%s") && text.contains("\"$ROLLBACK_VERSION\""));
    }
}
