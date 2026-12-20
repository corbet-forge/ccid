//! `.forgejo/workflows/deliver.yml`: the delivery of the repository's Worker programs.
//!
//! ```text
//! push to main:   build (the CI check, no credential) -> deliver-<target> (starts the host unit)
//! dispatch:       rollback-<target>                     (starts the host unit with the rollback request)
//! ```
//!
//! The rendered job holds no key and STARTS THE HAND-OFF; a build the workflow runs is a CI check, never the source of what goes out.
//!
//! * `build` runs the repository's code (the release tool's `worker build`) in a job that holds no credential. It checks that the
//!   release builds; nothing it makes is handed on.
//! * `deliver-<target>` and `rollback-<target>` hold nothing: their one step writes a request file and starts the HOST UNIT
//!   (`<unit>@<instance>.service`, by default `delivery`). The host side is a PAIR of units: a build unit without any credential
//!   that re-checks the gates itself (the forge-verified signature of an allowed key, the commit on main, every CI status green) and
//!   only then runs the repository's build into a spool only it can write, and a unit that holds the provider's token (a systemd
//!   credential), checks the gates again, NEVER runs repository code, and delivers. A branch of the repository can start the units
//!   and nothing else; the request is an untrusted claim. The units are not deployed by ccid.
//! * `destination = "release"` (a deployment that has no host unit; rendered while the pinned release tool has `worker publish
//!   --to-release`) adds a `release` job between them: it puts the bundle, `release.json` and `SHA256SUMS` into a forge release of
//!   this repository with the job token. A release is writable by every run's job token, so this is the declared weaker route only.
//!
//! The request (one small file, `$CCID_DELIVERY_REQUEST_DIR` or `$HOME/requests/delivery`, named after the instance) is
//! `REPO=<owner/name>`, `TARGET=<target>`, `RUN=<run id>-<attempt>` and, for a rollback, `ROLLBACK_TO=<version id>`. The instance is
//! `<commit>.<target>` for a delivery and `<commit>.<target>.rollback-<run id>` for a rollback.

use super::decl::{Kind, Program, Target};
use super::steps::{download, source_step, strip_credentials, upload, PUSH_MAIN};
use super::yaml::{self, Job, Role, Step, Workflow};
use super::{quote, tools, tools_step_with, Deliver, RUNNER};
use crate::{failure, Result};
use std::collections::BTreeSet;

pub(super) const WORKFLOW: &str = ".forgejo/workflows/deliver.yml";

fn artifact(program: &str) -> String {
    format!("release-{program}")
}

fn sums_artifact(program: &str) -> String {
    format!("release-sums-{program}")
}

/// Whether the release tool this ccid renders for has `worker publish --to-release`. The answer is the declared table
/// [`tools::CIDR_FLAGS`] (the tool has it since e683837); it is what turns the `release`
/// destination on, like `Channel::rendered` for the channels.
fn cidr_publishes_to_release() -> bool {
    tools::cidr_has("worker publish", "--to-release")
}

/// The build job: the repository's code runs here and nothing here holds a credential. It is the CI check; with `hand_over` (the
/// `release` destination) it also hands the bundle and its sums to the release job as artifacts of the run.
fn build_job(programs: &[&str], hand_over: bool, tools_body: &str) -> Job {
    let mut job = Job::new("build", RUNNER);
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![("contents".into(), "read".into())];
    job.steps
        .push(tools_step_with(&["cidr"], RUNNER, tools_body));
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
        if hand_over {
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
    }
    job
}

/// The release job of the `release` destination (a deployment with no host unit): the bundle, `release.json` and `SHA256SUMS` the
/// build job made are put into a forge release of THIS repository with the job token (it can write releases and assets; it cannot
/// write generic packages). Every run of the repository can write such a release, so the delivery side must treat it as an untrusted
/// source; where a host unit exists this route is not used.
fn release_job(programs: &[&str], tools_body: &str) -> Job {
    let mut job = Job::new("release", RUNNER);
    job.needs = vec!["build".into()];
    job.condition = Some(PUSH_MAIN.to_owned());
    // `worker publish --to-release` also records the digest of `SHA256SUMS` as the commit status `release-sums/<tag>` (once; cidd
    // compares it), so this job may write statuses besides the release. It keeps the main-only condition above.
    job.permissions = vec![
        ("contents".into(), "write".into()),
        ("statuses".into(), "write".into()),
    ];
    job.steps
        .push(tools_step_with(&["cidr"], RUNNER, tools_body));
    for program in programs {
        let dir = format!("$RUNNER_TEMP/release/{program}");
        job.steps.push(download(
            &format!("Take the {program} release of this run"),
            &artifact(program),
            &format!("${{{{ runner.temp }}}}/release/{program}"),
        ));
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
                     \"$CIDR_BIN\" worker publish --out \"{dir}\" --forge \"$GITHUB_SERVER_URL\" --repo \"$GITHUB_REPOSITORY\" --program {} --commit \"$GITHUB_SHA\" --token-file \"$token_file\" --to-release\n",
                    quote(program)
                ),
            )
            .env("CIDR_FORGE_TOKEN", "${{ github.token }}"),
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

fn deliver_job(config: &Deliver, target: &Target, after: &str) -> Job {
    let mut job = Job::new(&format!("deliver-{}", target.name), RUNNER);
    job.needs = vec![after.into()];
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

/// The workflow for the targets of `.ci/delivery.toml`, with the tools-step body `tools_body` (a declared previous body during a transition check).
pub(super) fn render_with_tools_body(
    marker: &str,
    config: &Deliver,
    targets: &[Target],
    programs: &[Program],
    tools_body: &str,
) -> Result<String> {
    render_with_tools(
        marker,
        config,
        targets,
        programs,
        cidr_publishes_to_release(),
        tools_body,
    )
}

/// The workflow with the release tool's capability named: a job that could only fail at run time is never rendered (the generator is
/// tested with the flag switched on).
#[cfg(test)]
fn render_with(
    marker: &str,
    config: &Deliver,
    targets: &[Target],
    programs: &[Program],
    to_release: bool,
) -> Result<String> {
    render_with_tools(marker, config, targets, programs, to_release, tools::SCRIPT)
}

fn render_with_tools(
    marker: &str,
    config: &Deliver,
    targets: &[Target],
    programs: &[Program],
    to_release: bool,
    tools_body: &str,
) -> Result<String> {
    // The spelling is folded before it is judged: `Release`, ` release ` and `PACKAGE` meet the same refusal as the plain word.
    match config.destination.trim().to_ascii_lowercase().as_str() {
        "package" => {
            return Err(failure(
                "[deliver] destination = \"package\" is refused: the job token cannot write generic packages on this forge, and no \
                 package credential reaches a job (no publishing credential is an Actions secret). The default, \"unit\", needs none: the \
                 host unit builds and delivers",
            ))
        }
        "release" if !to_release => {
            return Err(failure(
                "[deliver] destination = \"release\" is refused: it renders `cidr worker publish --to-release`, which the release tool \
                 this ccid renders for (the table `CIDR_FLAGS`) does not have. A release is also writable by every run of the repository; where a host unit \
                 exists, leave destination at its default (\"unit\")",
            ))
        }
        _ => {}
    }
    config.validate()?;
    let release = config.destination == "release";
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
    let mut jobs = vec![build_job(&used, release, tools_body)];
    if release {
        jobs.push(release_job(&used, tools_body));
    }
    let after = if release { "release" } else { "build" };
    for target in targets {
        jobs.push(deliver_job(config, target, after));
    }
    for target in targets {
        jobs.push(rollback_job(config, target));
    }
    let workflow = Workflow {
        comments: vec![
            "Delivery of this repository's Worker programs (.ci/delivery.toml).".into(),
            "Push to main: `build` is the CI check (it runs the repository's code and holds no credential; nothing it makes goes out);".into(),
            format!("`deliver-<target>` holds nothing: it only starts the host unit `{}@<commit>.<target>`, which builds from the commit it", config.unit),
            "verified itself, checks every gate and delivers with the provider's token.".into(),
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
    use crate::render::pipeline::tools::undeclared;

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

    fn site() -> (Vec<Target>, Vec<Program>) {
        (
            vec![Target {
                name: "site".into(),
                program: "site".into(),
            }],
            vec![Program {
                name: "site".into(),
                kind: Kind::Worker,
                legs: Vec::new(),
                seal: false,
                calls_ccid: false,
                channels: Vec::new(),
            }],
        )
    }

    fn weaker_route(destination: &str) -> Deliver {
        Deliver {
            destination: destination.into(),
            ..Deliver::default()
        }
    }

    /// The release tool as it will be when `worker publish --to-release` exists: `--repo` instead of `--owner`.
    const WITH_TO_RELEASE: &[(&str, &[&str])] = &[
        (
            "worker build",
            &["--repo-root", "--program", "--commit", "--out"],
        ),
        (
            "worker publish",
            &[
                "--to-release",
                "--out",
                "--forge",
                "--repo",
                "--program",
                "--commit",
                "--token-file",
            ],
        ),
    ];

    #[test]
    fn the_release_job_is_rendered_only_for_the_release_destination_and_calls_what_the_tool_will_have(
    ) {
        let (targets, programs) = site();
        // The default: build (the check) and the hand-off; no job writes anything and nothing is handed on.
        let text = render_with("m", &Deliver::default(), &targets, &programs, false).unwrap();
        assert!(!text.contains("\n  release:\n") && !text.contains("worker publish"));
        assert!(
            text.contains("\n  deliver-site:\n    needs: [build]\n"),
            "{text}"
        );
        assert!(!text.contains("upload-artifact") && !text.contains("contents: write"));
        // With the flag the tool will have, the weaker route renders its `release` job in between.
        let text = render_with("m", &weaker_route("release"), &targets, &programs, true).unwrap();
        assert!(
            text.contains("\n  deliver-site:\n    needs: [release]\n"),
            "{text}"
        );
        assert!(text.contains("contents: write") && !text.contains("packages:"));
        // The job also records the release-sums status, so it (and no other job of the workflow) may write statuses, on main only.
        assert_eq!(text.matches("statuses: write").count(), 1, "{text}");
        let release = text
            .split("\n  release:\n")
            .nth(1)
            .and_then(|rest| rest.split("\n  deliver-").next())
            .unwrap();
        assert!(release.contains("statuses: write"), "{release}");
        assert!(release.contains(PUSH_MAIN), "{release}");
        assert!(!text.contains("--owner") && !text.contains("FORGE_OWNER"));
        assert!(text.contains("--repo \"$GITHUB_REPOSITORY\" --program 'site'"));
        assert_eq!(undeclared(&text, WITH_TO_RELEASE), Vec::<String>::new());
        // The pinned tool has every flag the job passes.
        assert_eq!(undeclared(&text, tools::CIDR_FLAGS), Vec::<String>::new());
        crate::render::pipeline::audit::check(&text).unwrap();
    }

    #[test]
    fn without_the_flag_the_release_destination_is_refused_and_a_variant_spelling_is_never_it() {
        let (targets, programs) = site();
        for spelling in ["release", "Release", " RELEASE ", "release\n"] {
            let error = render_with("m", &weaker_route(spelling), &targets, &programs, false)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("--to-release") && error.contains("is refused"),
                "{spelling:?}: {error}"
            );
            // With the capability on, a variant is still no destination: it never renders as the weaker route.
            let error = render_with("m", &weaker_route(spelling), &targets, &programs, true);
            if spelling == "release" {
                assert!(error.is_ok());
            } else {
                assert!(
                    error
                        .unwrap_err()
                        .to_string()
                        .contains("destination must be"),
                    "{spelling:?}"
                );
            }
        }
        for spelling in ["package", "Package", " PACKAGE\t"] {
            for capable in [false, true] {
                let error = render_with("m", &weaker_route(spelling), &targets, &programs, capable)
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains("generic packages") && error.contains("is refused"),
                    "{spelling:?}: {error}"
                );
            }
        }
        // The pinned tool has the flag: the real renderer renders the weaker route.
        assert!(render_with_tools_body(
            "m",
            &weaker_route("release"),
            &targets,
            &programs,
            tools::SCRIPT
        )
        .is_ok());
    }
}
