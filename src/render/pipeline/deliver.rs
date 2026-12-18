//! `.forgejo/workflows/deliver.yml`: the delivery of the repository's Worker programs as jobs of its own pipeline.
//!
//! ```text
//! push to main:   build (no credential) -> release (job token) -> deliver-<target> (the one job that holds the provider token)
//! dispatch:       rollback-<target>
//! ```
//!
//! * `build` runs the repository's code (the release tool's `worker build`) in a job that holds no credential and hands over
//!   the release's files and their `SHA256SUMS` as artifacts.
//! * `release` publishes those files to the forge's generic package registry with the job token (the release tool checks the
//!   sums first); it runs no repository code.
//! * `deliver-<target>` has no checkout and runs no repository code. Its one secret-bearing step starts the delivery tool
//!   through `ccid step-run`, with the sums the build job produced (never the registry copy), a SIGTERM grace and a timeout.
//!   `not_permitted` and `not_activated` end green with a pending commit status; the `summary` step shows its description.
//!
//! The contract with the delivery tool (`cidd deliver`) is in its repository (`docs/job-contract.md`); the rule about where a
//! credential may appear is `docs/pipeline.md`.

use super::decl::{Kind, Program, Target};
use super::yaml::{self, Job, Role, Step, Workflow};
use super::{quote, ssh_url, tools_step, Deliver, RUNNER};
use crate::{failure, Result};
use std::collections::BTreeSet;

pub(super) const WORKFLOW: &str = ".forgejo/workflows/deliver.yml";

/// Seconds the delivery tool gets between SIGTERM and SIGKILL when the job's own backstop fires.
const GRACE_SECS: u64 = 30;
/// The backstop `timeout` fires this long after the delivery deadline; the job's timeout is 300 s after the deadline.
const BACKSTOP_SECS: u64 = 240;
const JOB_SLACK_SECS: u64 = 300;

const PUSH_MAIN: &str = "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}";

/// The job's timeout in whole minutes: the delivery deadline plus 300 s.
pub(super) fn timeout_minutes(deadline_secs: u64) -> u32 {
    (deadline_secs + JOB_SLACK_SECS).div_ceil(60) as u32
}

fn validate(config: &Deliver, known_hosts: &[String], targets: &[Target]) -> Result<()> {
    super::secret_name("[deliver] secret", &config.secret)?;
    ssh_url("[deliver] permit_repo", &config.permit_repo)?;
    if config.fetch_keys.is_empty() {
        return Err(failure(
            "[deliver] fetch_keys must name the read-only deploy key of the declarations repository",
        ));
    }
    for key in &config.fetch_keys {
        super::secret_name("[deliver] fetch_keys", key)?;
        if *key == config.secret {
            return Err(failure(
                "[deliver] fetch_keys and secret name the same Actions secret",
            ));
        }
    }
    if known_hosts.is_empty() {
        return Err(failure(
            "known_hosts must list at least one host key when [deliver] reads the permit over ssh",
        ));
    }
    if !(10..=3600).contains(&config.deadline_secs) {
        return Err(failure(
            "[deliver] deadline_secs must be between 10 and 3600",
        ));
    }
    if targets.is_empty() {
        return Err(failure(format!(
            "{} declares no target",
            super::decl::DELIVERY_FILE
        )));
    }
    Ok(())
}

fn artifact(program: &str) -> String {
    format!("release-{program}")
}

fn sums_artifact(program: &str) -> String {
    format!("release-sums-{program}")
}

/// A step that runs the repository's code: no variable that can hold a credential survives into it.
pub(super) fn strip_credentials(command: &str) -> String {
    format!(
        "set -eu\n\
         # This step runs the repository's code. Nothing that can hold a credential reaches it: every variable named like one is removed first.\n\
         for name in $(env | sed -n 's/^\\([A-Za-z_][A-Za-z0-9_]*\\)=.*/\\1/p'); do\n  \
         case \"$name\" in\n    \
         *[Tt][Oo][Kk][Ee][Nn]*|*[Ss][Ee][Cc][Rr][Ee][Tt]*|*[Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]*|*[Cc][Rr][Ee][Dd][Ee][Nn][Tt][Ii][Aa][Ll]*|*[Pp][Rr][Ii][Vv][Aa][Tt][Ee]_[Kk][Ee][Yy]*|*[Aa][Pp][Ii]_[Kk][Ee][Yy]*) unset \"$name\" ;;\n  \
         esac\n\
         done\n\
         {command}\n"
    )
}

/// The source of the commit, fetched with the job token passed to ONE git command: nothing is written to the repository's
/// configuration, so no later step finds a credential in `.git` (the equivalent of `persist-credentials: false`).
pub(super) fn source_step() -> Step {
    Step::run(
        "Fetch the source without keeping a credential",
        Role::Fetch,
        "set -eu\n\
         git init --quiet .\n\
         git remote add origin \"${{ github.server_url }}/${{ github.repository }}.git\"\n\
         git -c \"http.extraHeader=Authorization: token $CCID_FORGE_TOKEN\" fetch --quiet --depth 1 origin \"${{ github.sha }}\"\n\
         GIT_LFS_SKIP_SMUDGE=1 git checkout --quiet --force --detach FETCH_HEAD\n\
         if git show FETCH_HEAD:.gitattributes 2>/dev/null | grep -q 'filter=lfs'; then\n  \
         git lfs install --local --skip-smudge\n  \
         git -c 'credential.helper=!f() { echo username=x-access-token; echo \"password=$CCID_FORGE_TOKEN\"; }; f' lfs pull origin\n\
         fi\n\
         git clean --quiet -ffdx\n"
            .to_owned(),
    )
    .env("CCID_FORGE_TOKEN", "${{ github.token }}")
}

fn upload(name: &str, artifact: &str, path: &str) -> Step {
    Step::uses(
        name,
        "actions/upload-artifact@v3",
        vec![
            ("name".into(), artifact.to_owned()),
            ("path".into(), path.to_owned()),
            ("if-no-files-found".into(), "error".into()),
        ],
    )
}

fn download(name: &str, artifact: &str, path: &str) -> Step {
    Step::uses(
        name,
        "actions/download-artifact@v3",
        vec![
            ("name".into(), artifact.to_owned()),
            ("path".into(), path.to_owned()),
        ],
    )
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

/// The release job: the files of the build are published to the forge's generic package registry with the job token.
fn release_job(programs: &[&str]) -> Job {
    let mut job = Job::new("release", RUNNER);
    job.needs = vec!["build".into()];
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![
        ("contents".into(), "read".into()),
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
                     \"$CIDR_BIN\" worker publish --out \"{dir}\" --forge \"$GITHUB_SERVER_URL\" --owner \"$FORGE_OWNER\" --program {} --commit \"$GITHUB_SHA\" --token-file \"$token_file\"\n",
                    quote(program)
                ),
            )
            .env("CIDR_FORGE_TOKEN", "${{ github.token }}")
            .env("FORGE_OWNER", "${{ github.repository_owner }}"),
        );
    }
    job
}

/// Show the commit status the delivery tool left: a delivery that waits for its permit or its first activation ends green and
/// says so here.
fn summary_step(target: &str) -> Step {
    let context = format!("delivery/{target}");
    Step::run(
        "Show the delivery status",
        Role::Fetch,
        format!(
            "set -eu\n\
             state=$(curl -q --fail --silent --location --max-time 30 -H \"Authorization: token $CCID_FORGE_TOKEN\" \"$GITHUB_SERVER_URL/api/v1/repos/$GITHUB_REPOSITORY/commits/$GITHUB_SHA/statuses\" | jq -r --arg c {} '[.[] | select(.context == $c)] | first // empty | \"\\(.status): \\(.description)\"' || true)\n\
             if [ -n \"$state\" ]; then\n  \
             echo \"{context} $state\"\n  \
             {{ echo \"### {context}\"; echo; echo \"$state\"; }} >> \"${{GITHUB_STEP_SUMMARY:-/dev/null}}\"\n\
             fi\n",
            quote(&context)
        ),
    )
    .when("${{ always() }}")
    .env("CCID_FORGE_TOKEN", "${{ github.token }}")
}

/// The delivery tool's command, started through `ccid step-run` so its environment carries the read-only fetch key's
/// `GIT_SSH_COMMAND` and none of the key material, under a backstop that sends SIGTERM and leaves the tool time to wind down.
fn tool_command(config: &Deliver, known_hosts: &[String], inner: &str) -> String {
    let mut words = vec!["exec \"$CCID_BIN\" step-run".to_owned()];
    for key in &config.fetch_keys {
        words.push(format!("--fetch-key {}", quote(key)));
    }
    for line in known_hosts {
        words.push(format!("--known-host {}", quote(line)));
    }
    words.push(format!(
        "-- timeout --signal=TERM --kill-after={GRACE_SECS} {} \"$CIDD_BIN\" {inner}",
        config.deadline_secs + BACKSTOP_SECS
    ));
    words.join(" \\\n  ")
}

fn secret_env(step: Step, config: &Deliver) -> Step {
    let mut step = step
        .env(
            "CIDD_CLOUDFLARE_TOKEN",
            &format!("${{{{ secrets.{} }}}}", config.secret),
        )
        .env("CIDD_FORGE_TOKEN", "${{ github.token }}");
    for key in &config.fetch_keys {
        step = step.env(
            &format!("CCID_FETCH_KEY_{key}"),
            &format!("${{{{ secrets.{key} }}}}"),
        );
    }
    step
}

fn common_arguments(config: &Deliver, target: &str) -> String {
    format!(
        "--forge \"$GITHUB_SERVER_URL\" --repo \"$GITHUB_REPOSITORY\" --commit \"$GITHUB_SHA\" --target {} \\\n    --run \"${{GITHUB_RUN_ID:?}}-${{GITHUB_RUN_ATTEMPT:?}}\" --permit-repo {} --deadline-secs {}",
        quote(target),
        quote(&config.permit_repo),
        config.deadline_secs
    )
}

fn deliver_job(config: &Deliver, known_hosts: &[String], target: &Target) -> Job {
    let mut job = Job::new(&format!("deliver-{}", target.name), RUNNER);
    job.needs = vec!["release".into()];
    job.condition = Some(PUSH_MAIN.to_owned());
    job.permissions = vec![
        ("contents".into(), "read".into()),
        ("packages".into(), "write".into()),
        ("statuses".into(), "write".into()),
    ];
    job.timeout_minutes = Some(timeout_minutes(config.deadline_secs));
    job.concurrency = Some((format!("deliver-{}", target.name), false));
    job.steps.push(tools_step(&["ccid", "cidd"], RUNNER));
    // The sums the build job of THIS run produced: the delivery tool requires the registry's copy to be byte-identical, which
    // proves nothing if both come from the registry.
    job.steps.push(download(
        &format!("Take the sums of this run's {} release", target.program),
        &sums_artifact(&target.program),
        "${{ runner.temp }}",
    ));
    let inner = format!(
        "deliver {} \\\n    --expect-sums \"$RUNNER_TEMP/SHA256SUMS\"",
        common_arguments(config, &target.name)
    );
    job.steps.push(secret_env(
        Step::run(
            &format!("Deliver {}", target.name),
            Role::Holder,
            format!("set -eu\n{}\n", tool_command(config, known_hosts, &inner)),
        ),
        config,
    ));
    job.steps.push(summary_step(&target.name));
    job
}

fn rollback_job(config: &Deliver, known_hosts: &[String], target: &Target) -> Job {
    let mut job = Job::new(&format!("rollback-{}", target.name), RUNNER);
    job.condition = Some(format!(
        "${{{{ github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main' && inputs.target == '{}' }}}}",
        target.name
    ));
    job.permissions = vec![
        ("contents".into(), "read".into()),
        ("packages".into(), "write".into()),
        ("statuses".into(), "write".into()),
    ];
    job.timeout_minutes = Some(timeout_minutes(config.deadline_secs));
    job.concurrency = Some((format!("deliver-{}", target.name), false));
    job.steps.push(tools_step(&["ccid", "cidd"], RUNNER));
    let inner = format!(
        "rollback {} \\\n    --to-version \"$ROLLBACK_VERSION\"",
        common_arguments(config, &target.name)
    );
    job.steps.push(
        secret_env(
            Step::run(
                &format!("Roll {} back", target.name),
                Role::Holder,
                format!("set -eu\n{}\n", tool_command(config, known_hosts, &inner)),
            ),
            config,
        )
        .env("ROLLBACK_VERSION", "${{ inputs.version }}"),
    );
    job.steps.push(summary_step(&target.name));
    job
}

/// The workflow for the targets of `.ci/delivery.toml`.
pub(super) fn render(
    marker: &str,
    config: &Deliver,
    known_hosts: &[String],
    targets: &[Target],
    programs: &[Program],
) -> Result<String> {
    validate(config, known_hosts, targets)?;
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
    let mut jobs = vec![build_job(&used), release_job(&used)];
    for target in targets {
        jobs.push(deliver_job(config, known_hosts, target));
    }
    for target in targets {
        jobs.push(rollback_job(config, known_hosts, target));
    }
    let workflow = Workflow {
        comments: vec![
            "Delivery of this repository's Worker programs (.ci/delivery.toml): a job of its own pipeline.".into(),
            "Push to main: `build` runs the repository's code and holds no credential, `release` publishes the files with the job token,".into(),
            "`deliver-<target>` starts the delivery tool; the provider's token is mapped into that one step only.".into(),
            "Dispatch on main: `rollback-<target>` returns a target to a named version.".into(),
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
    fn the_job_timeout_is_the_deadline_plus_300_seconds_rounded_up() {
        assert_eq!(timeout_minutes(120), 7);
        assert_eq!(timeout_minutes(60), 6);
        assert_eq!(timeout_minutes(61), 7);
        assert_eq!(timeout_minutes(3600), 65);
    }

    #[test]
    fn the_backstop_always_ends_before_the_job_timeout() {
        for deadline in [10, 120, 600, 3600] {
            assert!(
                deadline + BACKSTOP_SECS + GRACE_SECS <= u64::from(timeout_minutes(deadline)) * 60,
                "{deadline}"
            );
        }
    }
}
