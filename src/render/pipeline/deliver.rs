//! `.forgejo/workflows/deliver.yml`: the delivery of the repository's Worker programs.
//!
//! ```text
//! push to main:   build (no credential) -> release (job token) -> deliver-<target> (starts the host unit)
//! dispatch:       rollback-<target>      (starts the host unit with the rollback request)
//! ```
//!
//! * `build` runs the repository's code (the release tool's `worker build`) in a job that holds no credential. It checks that the
//!   release builds and hands the bundle and its `SHA256SUMS` over as artifacts of the run.
//! * `release` puts the bundle, `release.json` and `SHA256SUMS` as assets of a forge release of this repository with the job token
//!   (it can write releases and assets; it cannot write generic packages).
//! * `deliver-<target>` and `rollback-<target>` hold nothing: their one step writes a request file and starts the HOST UNIT
//!   (`<unit>@<instance>.service`, by default `delivery`). The unit holds the provider's token as a systemd credential and NEVER
//!   builds (repository code and dependency build scripts do not run beside a credential): it fetches the release's assets, verifies
//!   the sums, the commit's signature and ancestry, the CI status and the permit, and only then runs the delivery tool. A branch of
//!   the repository can start the unit and nothing else; the request is an untrusted claim. The unit is not deployed by ccid.
//!
//! The request (one small file, `$CCID_DELIVERY_REQUEST_DIR` or `$HOME/requests/delivery`, named after the instance) is
//! `REPO=<owner/name>`, `TARGET=<target>`, `RUN=<run id>-<attempt>` and, for a rollback, `ROLLBACK_TO=<version id>`. The instance is
//! `<commit>.<target>` for a delivery and `<commit>.<target>.rollback-<run id>` for a rollback.

use super::decl::{Kind, Program, Target};
use super::steps::{download, source_step, strip_credentials, upload, PUSH_MAIN};
use super::yaml::{self, Job, Role, Step, Workflow};
use super::{quote, tools_step, Deliver, RUNNER};
use crate::{failure, Result};
use std::collections::BTreeSet;

pub(super) const WORKFLOW: &str = ".forgejo/workflows/deliver.yml";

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

/// The release job: the bundle, `release.json` and `SHA256SUMS` the build job made are put where the host unit can fetch them with
/// nothing but the forge: assets of a forge release of THIS repository, which the job token can write (it cannot write generic
/// packages). The unit never builds: it fetches these files, verifies their sums, the commit's signature and ancestry, the CI status
/// and the permit, and only then delivers.
fn release_job(config: &Deliver, programs: &[&str]) -> Job {
    let mut job = Job::new("release", RUNNER);
    job.needs = vec!["build".into()];
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![
        ("contents".into(), "write".into()),
        ("packages".into(), "write".into()),
    ];
    job.steps.push(tools_step(&["cidr"], RUNNER));
    for program in programs {
        let dir = format!("$RUNNER_TEMP/release/{program}");
        job.steps.push(download(
            &format!("Take the {program} release of this run"),
            &artifact(program),
            &format!("${{{{ runner.temp }}}}/release/{program}"),
        ));
        // Where the files go is the release tool's `worker publish` destination: `--to-release --repo <this repository>` puts them
        // into a forge release of this repository as assets (the tool has not got this destination yet), the default of an earlier
        // tool, the generic package registry, takes no extra word.
        let destination = if config.destination == "release" {
            " --to-release --repo \"$GITHUB_REPOSITORY\""
        } else {
            ""
        };
        job.steps.push(
            Step::run(
                &format!("Publish {program}"),
                Role::Holder,
                format!(
                    "set -eu\n\
                     umask 077\n\
                     token_file=\"$RUNNER_TEMP/forge-token.$$\"\n\
                     trap 'rm -f \"$token_file\"' EXIT\n\
                     printf '%s' \"$CIDR_FORGE_TOKEN\" > \"$token_file\"\n\
                     \"$CIDR_BIN\" worker publish --out \"{dir}\" --forge \"$GITHUB_SERVER_URL\" --owner \"$FORGE_OWNER\" --program {} --commit \"$GITHUB_SHA\" --token-file \"$token_file\"{destination}\n",
                    quote(program)
                ),
            )
            .env("CIDR_FORGE_TOKEN", "${{ github.token }}")
            .env("FORGE_OWNER", "${{ github.repository_owner }}"),
        );
    }
    job
}

/// The one step of a delivery or rollback job: write the request, start the unit, return. The unit queues its own runs.
fn handoff_step(name: &str, start: &str, unit: &str, target: &str, rollback: bool) -> Step {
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
             {start} start --no-block \"{unit}@$instance.service\"\n\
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
    job.needs = vec!["release".into()];
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![("contents".into(), "read".into())];
    job.timeout_minutes = Some(5);
    job.concurrency = Some((format!("deliver-{}", target.name), false));
    job.steps.push(handoff_step(
        &format!("Hand {} to the delivery unit", target.name),
        &config.start,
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
        &config.start,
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
    let mut jobs = vec![build_job(&used), release_job(config, &used)];
    for target in targets {
        jobs.push(deliver_job(config, target));
    }
    for target in targets {
        jobs.push(rollback_job(config, target));
    }
    let workflow = Workflow {
        comments: vec![
            "Delivery of this repository's Worker programs (.ci/delivery.toml).".into(),
            "Push to main: `build` runs the repository's code and holds no credential; `release` puts the bundle, release.json and SHA256SUMS".into(),
            "into a release of this repository with the job token; `deliver-<target>` holds nothing: it only starts the host unit".into(),
            format!("`{}@<commit>.<target>`, which holds the provider's token, never builds, fetches those files and checks every gate itself.", config.unit),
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
        let step = handoff_step("x", "systemctl", "delivery", "site", false);
        let text = step.run.unwrap();
        assert!(text.contains("instance=\"$GITHUB_SHA.site\""), "{text}");
        assert!(text.contains("systemctl start --no-block \"delivery@$instance.service\""));
        assert!(!text.contains("ROLLBACK_TO"));
        let step = handoff_step("x", "systemctl", "delivery", "site", true);
        let text = step.run.unwrap();
        assert!(
            text.contains("$GITHUB_SHA.site.rollback-${GITHUB_RUN_ID:?}"),
            "{text}"
        );
        assert!(text.contains("ROLLBACK_TO=%s") && text.contains("\"$ROLLBACK_VERSION\""));
    }
}
