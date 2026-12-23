//! `.forgejo/workflows/release.yml`: the releases of `.ci/release.toml` as jobs of the repository's pipeline, driving the
//! release tool (`cidr release ...`): the draft, the platform legs, the seal and the promotion, ending in a hand-off.
//!
//! ```text
//! dispatch on main:
//!   preflight -> build -> upload -> leg-windows -> leg-macos -> promote -> handoff
//!   (token)      (none)   (token)   (per OS label)               (stage, seal, promote)  (starts the host unit; no credential)
//! ```
//!
//! One workflow per program (`release.yml`, or `release-<program>.yml` when the file declares several). The release is cut
//! by a deliberate dispatch, as ever: a push does not release. Everything up to the built, recorded release uses the JOB TOKEN
//! alone: `preflight`, `upload`, the draft fetch and put of a leg, `stage` and `promote` hold it and run only our own binary;
//! `build`, a leg's command and the seal run the repository's code and hold nothing. A leg is a job on its OS label that exists
//! only when the version holds a platform of that OS (the `build` job says so in its outputs).
//!
//! The channels the release table declares (registries, JSR, Typst Universe, the AUR, Debian, the taps) are NOT published by this
//! workflow: no registry, provider or signing credential is an Actions secret. The last job, `handoff`, holds no key; it writes a
//! request and starts the HOST UNIT (`<unit>@<commit>.service`, by default `release-publish`), which holds the keys as systemd credentials,
//! re-checks the gates itself (signed commit, on main, CI status, the record's hashes) and publishes every declared channel with a
//! journal for each destination. The request file is `REPO=<owner/name>` and `TAG=<tag>`, the tag the release tool's upload
//! names in its outputs (`v<version>`, or `<program>-v<version>` for a product), named after the commit. What this workflow builds before
//! the hand-off is a CI check of the release, never the authority for what goes out: the unit verifies the commit itself.

use super::decl::Program;
use super::steps::{download, release_source_step, strip_credentials, upload};
use super::yaml::{self, Job, Role, Step, Workflow};
use super::{quote, tools_step_with, Publish, RUNNER};
use crate::{failure, Result};
use std::{collections::BTreeMap, path::PathBuf};

/// The path of the workflow of one program.
fn path(program: &Program, several: bool) -> PathBuf {
    if several {
        PathBuf::from(format!(".forgejo/workflows/release-{}.yml", program.name))
    } else {
        PathBuf::from(".forgejo/workflows/release.yml")
    }
}

fn leg_job_id(os: &str) -> String {
    format!("leg-{os}")
}

/// `(needs.<job>.result == 'success' || needs.<job>.result == 'skipped')`: a leg the version does not hold is skipped.
fn done(job: &str) -> String {
    format!("(needs.{job}.result == 'success' || needs.{job}.result == 'skipped')")
}

/// A step that runs one of our own commands with the job token and nothing else.
fn token_step(name: &str, command: &str) -> Step {
    Step::run(name, Role::Holder, format!("set -eu\n{command}\n"))
        .env("CIDR_FORGE_TOKEN", "${{ github.token }}")
}

/// The ref condition of the jobs that start or write a release: only a dispatch on main runs them.
const MAIN_ONLY: &str = "github.ref == 'refs/heads/main'";

fn base_job(id: &str, runs_on: &str, writes: bool) -> Job {
    let mut job = Job::new(id, runs_on);
    job.permissions = vec![
        (
            "contents".into(),
            if writes { "write" } else { "read" }.into(),
        ),
        ("statuses".into(), "read".into()),
    ];
    // The release tool names the commit it releases from this variable (and from nothing a step could change).
    job.env = vec![("CI_COMMIT_SHA".into(), "${{ github.sha }}".into())];
    job
}

fn workflow(
    marker: &str,
    config: &Publish,
    program: &Program,
    several: bool,
    tools_body: &str,
) -> String {
    let which = format!("--program {}", quote(&program.name));
    let tool = |os: &str| tools_step_with(&["cidr"], os, tools_body);
    // A job that runs the repository's commands: when they start `ccid`, it is fetched by digest too and put on `PATH`
    // (cidr hands a command `PATH` but no `CCID_BIN`).
    let code_tools = |os: &str| -> Vec<Step> {
        if program.calls_ccid {
            vec![
                tools_step_with(&["cidr", "ccid"], os, tools_body),
                Step::run(
                    "Put ccid on PATH",
                    Role::Fetch,
                    "dirname \"$CCID_BIN\" >> \"$GITHUB_PATH\"".to_owned(),
                ),
            ]
        } else {
            vec![tool(os)]
        }
    };
    let mut jobs: Vec<Job> = Vec::new();

    // The first look: refuse a release that must not start, before anything is built.
    let mut preflight = base_job("preflight", RUNNER, false);
    // Every later job needs it, so a dispatch on another branch stops here and the release jobs below are skipped.
    preflight.condition = Some(format!("${{{{ {MAIN_ONLY} }}}}"));
    preflight.steps.push(tool(RUNNER));
    preflight.steps.push(release_source_step());
    preflight.steps.push(token_step(
        "Preflight",
        &format!("\"$CIDR_BIN\" release preflight --repo . {which}"),
    ));
    jobs.push(preflight);

    // The build runs the repository's code and holds nothing; it says which legs the version needs.
    let mut build = base_job("build", RUNNER, false);
    build.needs = vec!["preflight".into()];
    build.steps.extend(code_tools(RUNNER));
    build.steps.push(release_source_step());
    if !program.legs.is_empty() {
        let mut plan =
            format!("platforms=$(\"$CIDR_BIN\" release platforms --repo . {which})\nlegs=\n");
        for os in &program.legs {
            plan.push_str(&format!(
                "if printf '%s\\n' \"$platforms\" | grep -q '^{os}-'; then legs=\"$legs {os}\"; fi\n"
            ));
        }
        plan.push_str("echo \"legs=${legs# }\" >> \"$GITHUB_OUTPUT\"\necho \"legs:${legs}\"");
        build
            .steps
            .push(Step::run("Plan the legs", Role::Code, strip_credentials(&plan)).id("plan"));
        build.outputs = vec![("legs".into(), "${{ steps.plan.outputs.legs }}".into())];
    }
    build.steps.push(Step::run(
        "Build",
        Role::Code,
        strip_credentials(&format!(
            "exec \"$CIDR_BIN\" release build --repo . {which} --out \"$RUNNER_TEMP/build\""
        )),
    ));
    build.steps.push(upload(
        "Hand over the build",
        "release-build",
        "${{ runner.temp }}/build",
    ));
    jobs.push(build);

    // The draft: every file of the build, in one release that exists once.
    let mut draft = base_job("upload", RUNNER, true);
    draft.needs = vec!["build".into()];
    // Its own condition, so the job token's release write never runs off main even if a later edit drops a `needs`.
    draft.condition = Some(format!("${{{{ {MAIN_ONLY} }}}}"));
    draft.steps.push(tool(RUNNER));
    draft.steps.push(release_source_step());
    draft.steps.push(download(
        "Take the build of this run",
        "release-build",
        "${{ runner.temp }}/build",
    ));
    draft.steps.push(
        token_step(
            "Upload",
            &format!("\"$CIDR_BIN\" release upload --repo . {which} --from \"$RUNNER_TEMP/build\""),
        )
        .id("upload"),
    );
    // The release tool names the public tag beside the version; the tag rule lives there alone.
    draft.outputs = vec![
        (
            "version".into(),
            "${{ steps.upload.outputs.version }}".into(),
        ),
        ("tag".into(), "${{ steps.upload.outputs.tag }}".into()),
    ];
    jobs.push(draft);

    // The legs, one after the other, each on its own label, each only when the version holds a platform of that OS.
    let mut before: Vec<String> = Vec::new();
    for os in &program.legs {
        let id = leg_job_id(os);
        let mut job = base_job(&id, os, true);
        job.needs = vec!["build".into(), "upload".into()];
        job.needs.extend(before.iter().cloned());
        let earlier: Vec<String> = before.iter().map(|b| format!(" && {}", done(b))).collect();
        job.condition = Some(format!(
            "${{{{ !cancelled() && needs.build.result == 'success' && needs.upload.result == 'success' && contains(needs.build.outputs.legs, '{os}'){} }}}}",
            earlier.concat()
        ));
        job.steps.extend(code_tools(os));
        job.steps.push(release_source_step());
        let leg = format!("{os} --repo . {which} --work \"$RUNNER_TEMP/leg\"");
        job.steps.push(token_step(
            &format!("Fetch the draft for the {os} leg"),
            &format!("\"$CIDR_BIN\" release leg fetch {leg}"),
        ));
        job.steps.push(Step::run(
            &format!("Run the {os} leg"),
            Role::Code,
            strip_credentials(&format!("exec \"$CIDR_BIN\" release leg run {leg}")),
        ));
        job.steps.push(token_step(
            &format!("Put the {os} leg's files into the draft"),
            &format!("\"$CIDR_BIN\" release leg put {leg}"),
        ));
        before.push(id);
        jobs.push(job);
    }

    // The promotion: stage the draft, seal it (the repository's command when it declares one; never a credential), make it public.
    let mut promote = base_job("promote", RUNNER, true);
    // `release promote` records the digest of the public `SHA256SUMS` as the commit status `release-sums/<tag>` (once; the publish
    // unit and cidd require it), so this job, and only this one, may write statuses. It keeps the main-only condition below.
    promote.permissions = vec![
        ("contents".into(), "write".into()),
        ("statuses".into(), "write".into()),
    ];
    promote.needs = vec!["upload".into()];
    promote.needs.extend(before.iter().cloned());
    let finished: Vec<String> = before.iter().map(|b| format!(" && {}", done(b))).collect();
    promote.condition = Some(format!(
        "${{{{ !cancelled() && needs.upload.result == 'success'{} && {MAIN_ONLY} }}}}",
        finished.concat()
    ));
    if program.seal {
        promote.steps.extend(code_tools(RUNNER));
    } else {
        promote.steps.push(tool(RUNNER));
    }
    promote.steps.push(release_source_step());
    let work = format!("--repo . {which} --work \"$RUNNER_TEMP/promote\"");
    promote.steps.push(token_step(
        "Stage the draft",
        &format!("\"$CIDR_BIN\" release stage {work}"),
    ));
    // Always: `release promote` refuses a draft without the marker only `release seal` writes, and the seal also checks that
    // nothing but the declared manifests changed. Without a declared seal command it runs no repository code, and the job
    // fetches only the release tool (above); it still runs without a credential, as the tool requires.
    promote.steps.push(Step::run(
        "Seal",
        Role::Code,
        strip_credentials(&format!("exec \"$CIDR_BIN\" release seal {work}")),
    ));
    promote.steps.push(token_step(
        "Promote",
        &format!("\"$CIDR_BIN\" release promote {work}"),
    ));
    jobs.push(promote);

    // The hand-off: the channels are published by the host unit, which holds the keys. The job only starts it.
    let mut handoff = Job::new("handoff", RUNNER);
    handoff.needs = vec!["upload".into(), "promote".into()];
    // Only a dispatch on main hands anything to the unit (the same condition the delivery jobs have).
    handoff.condition = Some(format!(
        "${{{{ !cancelled() && needs.promote.result == 'success' && {MAIN_ONLY} }}}}"
    ));
    handoff.permissions = vec![("contents".into(), "read".into())];
    handoff.timeout_minutes = Some(5);
    handoff.steps.push(
        Step::run(
            "Hand the release to the publication unit",
            Role::Handoff,
            format!(
                "set -eu\n\
                 # The host declares the request directory once; it lies in the runner's state directory, the HOME of the job.\n\
                 dir=\"${{CCID_RELEASE_REQUEST_DIR:-$HOME/requests/release}}\"\n\
                 # The tag is the release tool's (`v<version>`, or `<program>-v<version>` for a product), taken as it is.\n\
                 case \"$RELEASE_TAG\" in ''|*[!A-Za-z0-9._-]*) echo \"the release names no plain tag: $RELEASE_TAG\" >&2; exit 1 ;; esac\n\
                 printf 'REPO=%s\\nTAG=%s\\n' \"$GITHUB_REPOSITORY\" \"$RELEASE_TAG\" > \"$dir/.$GITHUB_SHA.tmp\"\n\
                 mv -f \"$dir/.$GITHUB_SHA.tmp\" \"$dir/$GITHUB_SHA\"\n\
                 # --no-block: the job only starts the unit; releases queue on the unit's own lock (one upload run at a time).\n\
                 {} start --no-block \"{}@$GITHUB_SHA.service\"\n\
                 echo \"started {}@$GITHUB_SHA; its outcome is the commit status release-publish\"\n",
                config.start, config.unit, config.unit
            ),
        )
        .env("RELEASE_TAG", "${{ needs.upload.outputs.tag }}"),
    );
    jobs.push(handoff);

    let name = if several {
        format!("release-{}", program.name)
    } else {
        "release".to_owned()
    };
    let group = format!("ccid-{name}-${{{{ github.ref }}}}");
    let mut comments = vec![
            "The release of this repository (.ci/release.toml), cut by the release tool. One run holds the whole release:".into(),
            "`upload` makes ONE draft of the exact commit, the platform legs test it on their own runners, `promote` makes it the public release.".into(),
            "Dispatch it on main; that is the one deliberate act. A newer dispatch waits for the run that holds the draft.".into(),
            "Steps that run the repository's code hold no credential; the other steps hold the job token and run only our own binary (see docs/pipeline.md).".into(),
            format!(
                "The last job holds no key and only starts the host unit `{}@<commit>`; what this run builds before it is the CI check,",
                config.unit
            ),
            "and the unit, which holds the keys, verifies the commit itself (signed by an allowed key, on main, CI green) and publishes the channels.".into(),
    ];
    if !program.channels.is_empty() {
        let names: Vec<&str> = program.channels.iter().map(|c| c.name()).collect();
        comments.push(format!("Declared channels: {}.", names.join(", ")));
    }
    let wf = Workflow {
        comments,
        name,
        on: vec!["  workflow_dispatch:".into()],
        concurrency: Some((group, false)),
        jobs,
    };
    yaml::emit(marker, &wf)
}

/// The release workflows of `.ci/release.toml`, one per released program, with the tools-step body `tools_body` (a declared previous body during a transition check).
pub(super) fn render_with_tools_body(
    marker: &str,
    config: &Publish,
    programs: &[Program],
    tools_body: &str,
) -> Result<BTreeMap<PathBuf, String>> {
    config.validate()?;
    let selected: Vec<&Program> = programs
        .iter()
        .filter(|program| program.is_released())
        .collect();
    if selected.is_empty() {
        return Err(failure(format!(
            "[publish] needs a binary, crate, npm, pypi or library program in {}",
            super::decl::RELEASE_FILE
        )));
    }
    let several = selected.len() > 1;
    Ok(selected
        .into_iter()
        .map(|program| {
            (
                path(program, several),
                workflow(marker, config, program, several, tools_body),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::pipeline::decl::{Channel, Kind};
    use crate::render::pipeline::tools;

    const MARKER: &str = "# Generated by ccid render v1; edit .ci/ccid.toml instead.\n";

    fn library() -> Program {
        Program {
            name: "lib".into(),
            kind: Kind::Crate,
            legs: Vec::new(),
            seal: false,
            calls_ccid: false,
            channels: vec![Channel::Crates, Channel::Jsr, Channel::Aur],
        }
    }

    #[test]
    fn the_declared_channels_are_listed_and_no_job_publishes_them() {
        let files =
            render_with_tools_body(MARKER, &Publish::default(), &[library()], tools::SCRIPT)
                .unwrap();
        let text = files.values().next().unwrap();
        assert!(
            text.contains("# Declared channels: crates, jsr, aur.\n"),
            "{text}"
        );
        assert!(text.contains(
            "# The last job holds no key and only starts the host unit `release-publish@<commit>`"
        ));
        assert!(text.contains("what this run builds before it is the CI check"));
        assert!(!text.contains("publish-") && !text.contains("secrets."));
        assert!(text.contains("\n  handoff:\n    needs: [upload, promote]\n"));
        crate::render::pipeline::audit::check(text).unwrap();
    }

    #[test]
    fn the_unit_is_a_parameter_with_a_default_and_a_name_that_is_plain() {
        let mut config = Publish::default();
        let text = render_with_tools_body(MARKER, &config, &[library()], tools::SCRIPT)
            .unwrap()
            .into_values()
            .next()
            .unwrap();
        assert!(text.contains("start --no-block \"release-publish@$GITHUB_SHA.service\""));
        config.unit = "release-publish-dry".into();
        let text = render_with_tools_body(MARKER, &config, &[library()], tools::SCRIPT)
            .unwrap()
            .into_values()
            .next()
            .unwrap();
        assert!(text.contains("\"release-publish-dry@$GITHUB_SHA.service\""));
        config.unit = "Release Publish; rm".into();
        assert!(render_with_tools_body(MARKER, &config, &[library()], tools::SCRIPT).is_err());
    }
}
