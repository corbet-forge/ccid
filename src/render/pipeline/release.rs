//! `.forgejo/workflows/release.yml`: the releases of `.ci/release.toml` as jobs of the repository's pipeline, driving the
//! release tool (`cidr release ...`): the draft, the platform legs, the seal, the promotion and the registry publishers.
//!
//! ```text
//! dispatch on main:
//!   preflight -> build -> upload -> leg-windows -> leg-macos -> promote -> publish-<channel> (one job per channel)
//!   (token)      (none)   (token)   (per OS label)               (stage, seal, promote)  (its credential only)
//! ```
//!
//! One workflow per program (`release.yml`, or `release-<program>.yml` when the file declares several). The release is cut
//! by a deliberate dispatch, as ever: a push does not release. Which step may hold a credential is the rule of `audit`:
//! `preflight`, `upload`, the draft fetch and put of a leg, `stage`, `promote` and the registry publishers hold the job token
//! (and a read token, and a registry token) and run only our own binary; `build`, a leg's command and the seal run the
//! repository's code and hold nothing. A leg is a job on its OS label that exists only when the version holds a platform of
//! that OS (the `build` job says so in its outputs).

use super::decl::{Channel, Program};
use super::steps::{download, source_step, strip_credentials, upload};
use super::yaml::{self, Job, Role, Step, Workflow};
use super::{quote, secret_name, tools_step, Publish, RUNNER};
use crate::{failure, Result};
use std::{collections::BTreeMap, path::PathBuf};

/// The `[publish]` key that names the package-manager repository (`owner/name`) of a tap channel.
fn tap_of(config: &Publish, channel: Channel) -> Option<(&Option<String>, &'static str)> {
    match channel {
        Channel::Homebrew => Some((&config.homebrew_tap, "homebrew_tap")),
        Channel::Scoop => Some((&config.scoop_tap, "scoop_tap")),
        _ => None,
    }
}

/// `owner/name`, of plain characters (it ends up in a command line).
fn repository_name(what: &str, value: &str) -> Result<()> {
    let plain = value.split_once('/').is_some_and(|(owner, name)| {
        let word = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        word(owner) && word(name)
    });
    if plain {
        Ok(())
    } else {
        Err(failure(format!("{what} must be owner/name, got {value:?}")))
    }
}

/// The Actions secret a channel's credential comes from, and the `[publish]` key that names it.
fn secret_of(config: &Publish, channel: Channel) -> (&Option<String>, &'static str) {
    match channel {
        Channel::Crates => (&config.crates_secret, "crates_secret"),
        Channel::Npm => (&config.npm_secret, "npm_secret"),
        Channel::Pypi => (&config.pypi_secret, "pypi_secret"),
        Channel::Jsr => (&config.jsr_secret, "jsr_secret"),
        Channel::Aur => (&config.aur_secret, "aur_secret"),
        Channel::Typst => (&config.typst_secret, "typst_secret"),
        Channel::Deb => (&config.deb_secret, "deb_secret"),
        Channel::Homebrew => (&config.homebrew_secret, "homebrew_secret"),
        Channel::Scoop => (&config.scoop_secret, "scoop_secret"),
    }
}

fn validate(config: &Publish, programs: &[&Program], rendered: fn(Channel) -> bool) -> Result<()> {
    let mut named: Vec<(&'static str, &String)> = Vec::new();
    for (key, value) in [
        ("read_secret", &config.read_secret),
        ("package_secret", &config.package_secret),
        ("crates_secret", &config.crates_secret),
        ("npm_secret", &config.npm_secret),
        ("pypi_secret", &config.pypi_secret),
        ("jsr_secret", &config.jsr_secret),
        ("aur_secret", &config.aur_secret),
        ("typst_secret", &config.typst_secret),
        ("deb_secret", &config.deb_secret),
        ("homebrew_secret", &config.homebrew_secret),
        ("scoop_secret", &config.scoop_secret),
    ] {
        if let Some(name) = value {
            secret_name(&format!("[publish] {key}"), name)?;
            if let Some((other, _)) = named.iter().find(|(_, known)| *known == name) {
                return Err(failure(format!(
                    "[publish] names the Actions secret {name} for both {other} and {key}: one secret, one purpose"
                )));
            }
            named.push((key, name));
        }
    }
    for (key, value) in [
        ("homebrew_tap", &config.homebrew_tap),
        ("scoop_tap", &config.scoop_tap),
    ] {
        if let Some(repository) = value {
            repository_name(&format!("[publish] {key}"), repository)?;
        }
    }
    // A channel the release tool has no command for is refused, never rendered as a job that can only fail at run time.
    for program in programs {
        if let Some(channel) = program.channels.iter().find(|c| !rendered(**c)) {
            return Err(failure(format!(
                "program {} goes to {}, but the release tool has no `release {} {}` yet: ccid renders no job for it and refuses the declaration until the tool has the command (remove {} from the program to release without it)",
                program.name,
                channel.name(),
                channel.command(),
                channel.name(),
                channel.name()
            )));
        }
    }
    for program in programs {
        for channel in program.channels.iter().filter(|c| rendered(**c)) {
            if let Some((tap, key)) = tap_of(config, *channel) {
                if tap.is_none() {
                    return Err(failure(format!(
                        "program {} has a {} tap: [publish] needs {key} (owner/name of the package-manager repository)",
                        program.name,
                        channel.name()
                    )));
                }
                // A tap's credential is optional: the tool takes the job token when there is none.
                continue;
            }
            let (secret, key) = secret_of(config, *channel);
            if secret.is_none() {
                return Err(failure(format!(
                    "program {} is published to {}: [publish] needs {key}",
                    program.name,
                    channel.name()
                )));
            }
        }
    }
    Ok(())
}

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

/// A step that runs one of our own commands with the job token and, when the repository declares one, the read-only token
/// in a file of its own that exists for this step only.
fn token_step(name: &str, config: &Publish, reads: bool, command: &str) -> Step {
    let step = Step::run(
        name,
        Role::Holder,
        match (&config.read_secret, reads) {
            (Some(_), true) => format!(
                "set -eu\n\
                 umask 077\n\
                 read_file=\"$RUNNER_TEMP/forge-read-token.$$\"\n\
                 trap 'rm -f \"$read_file\"' EXIT\n\
                 printf '%s' \"$FORGE_READ_TOKEN\" > \"$read_file\"\n\
                 unset FORGE_READ_TOKEN\n\
                 export CIDR_FORGE_READ_TOKEN_FILE=\"$read_file\"\n\
                 {command}\n"
            ),
            _ => format!("set -eu\n{command}\n"),
        },
    )
    .env("CIDR_FORGE_TOKEN", "${{ github.token }}");
    match (&config.read_secret, reads) {
        (Some(secret), true) => {
            step.env("FORGE_READ_TOKEN", &format!("${{{{ secrets.{secret} }}}}"))
        }
        _ => step,
    }
}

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

fn workflow(marker: &str, config: &Publish, program: &Program, several: bool) -> String {
    let which = format!("--program {}", quote(&program.name));
    let tool = |os: &str| tools_step(&["cidr"], os);
    let mut jobs: Vec<Job> = Vec::new();

    // The first look: refuse a release that must not start, before anything is built.
    let mut preflight = base_job("preflight", RUNNER, false);
    preflight.steps.push(tool(RUNNER));
    preflight.steps.push(source_step());
    preflight.steps.push(token_step(
        "Preflight",
        config,
        false,
        &format!("\"$CIDR_BIN\" release preflight --repo . {which}"),
    ));
    jobs.push(preflight);

    // The build runs the repository's code and holds nothing; it says which legs the version needs.
    let mut build = base_job("build", RUNNER, false);
    build.needs = vec!["preflight".into()];
    build.steps.push(tool(RUNNER));
    build.steps.push(source_step());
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
    draft.steps.push(tool(RUNNER));
    draft.steps.push(source_step());
    draft.steps.push(download(
        "Take the build of this run",
        "release-build",
        "${{ runner.temp }}/build",
    ));
    draft.steps.push(token_step(
        "Upload",
        config,
        false,
        &format!("\"$CIDR_BIN\" release upload --repo . {which} --from \"$RUNNER_TEMP/build\""),
    ));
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
        job.steps.push(tool(os));
        job.steps.push(source_step());
        let leg = format!("{os} --repo . {which} --work \"$RUNNER_TEMP/leg\"");
        job.steps.push(token_step(
            &format!("Fetch the draft for the {os} leg"),
            config,
            true,
            &format!("\"$CIDR_BIN\" release leg fetch {leg}"),
        ));
        job.steps.push(Step::run(
            &format!("Run the {os} leg"),
            Role::Code,
            strip_credentials(&format!("exec \"$CIDR_BIN\" release leg run {leg}")),
        ));
        job.steps.push(token_step(
            &format!("Put the {os} leg's files into the draft"),
            config,
            false,
            &format!("\"$CIDR_BIN\" release leg put {leg}"),
        ));
        before.push(id);
        jobs.push(job);
    }

    // The promotion: stage the draft, seal it (the repository's command, no credential), make it public.
    let mut promote = base_job("promote", RUNNER, true);
    promote.needs = vec!["upload".into()];
    promote.needs.extend(before.iter().cloned());
    let finished: Vec<String> = before.iter().map(|b| format!(" && {}", done(b))).collect();
    promote.condition = Some(format!(
        "${{{{ !cancelled() && needs.upload.result == 'success'{} }}}}",
        finished.concat()
    ));
    promote.steps.push(tool(RUNNER));
    promote.steps.push(source_step());
    let work = format!("--repo . {which} --work \"$RUNNER_TEMP/promote\"");
    promote.steps.push(token_step(
        "Stage the draft",
        config,
        true,
        &format!("\"$CIDR_BIN\" release stage {work}"),
    ));
    if program.seal {
        promote.steps.push(Step::run(
            "Seal",
            Role::Code,
            strip_credentials(&format!("exec \"$CIDR_BIN\" release seal {work}")),
        ));
    }
    promote.steps.push(token_step(
        "Promote",
        config,
        true,
        &format!("\"$CIDR_BIN\" release promote {work}"),
    ));
    jobs.push(promote);

    // The channels: after the public release, each destination is a job of its own (a destination that is deferred or stopped
    // leaves the others green, and re-running it reads the journal and the destination and builds nothing). The credential of a
    // channel reaches the step that publishes to it and no other; it is handed to the tool in a file that exists for that step only.
    for channel in &program.channels {
        let id = channel.job();
        let mut publish = base_job(&id, RUNNER, false);
        publish.needs = vec!["promote".into()];
        publish.permissions = vec![
            ("contents".into(), "read".into()),
            ("packages".into(), "write".into()),
            ("statuses".into(), "write".into()),
        ];
        publish.steps.push(tool(RUNNER));
        publish.steps.push(source_step());
        let step = if let Some((tap, _)) = tap_of(config, *channel) {
            // `release tap <manager> --tap OWNER/NAME`: the credential that writes the package-manager repository is
            // `CIDR_TAP_TOKEN` (else the job token); the tool reads the public release with the job token.
            let tap = tap.as_deref().unwrap_or_default();
            let mut step = Step::run(
                &format!("Write the tap of {}", channel.name()),
                Role::Holder,
                format!(
                    "set -eu\n\"$CIDR_BIN\" release tap {} --repo . {which} --tap {}\n",
                    channel.name(),
                    quote(tap)
                ),
            )
            .env(
                "CIDR_FORGE_TOKEN",
                &super::package_token(&config.package_secret),
            );
            if let (Some(secret), _) = secret_of(config, *channel) {
                step = step.env("CIDR_TAP_TOKEN", &format!("${{{{ secrets.{secret} }}}}"));
            }
            step
        } else {
            // A registry or an upload: the credential is a file that exists for this step only (`--token-file`).
            let (secret, _) = secret_of(config, *channel);
            let mut step = Step::run(
                &format!("Publish to {}", channel.name()),
                Role::Holder,
                format!(
                    "set -eu\n\
                     umask 077\n\
                     token_file=\"$RUNNER_TEMP/channel-token.$$\"\n\
                     trap 'rm -f \"$token_file\"' EXIT\n\
                     printf '%s' \"$CHANNEL_TOKEN\" > \"$token_file\"\n\
                     unset CHANNEL_TOKEN\n\
                     \"$CIDR_BIN\" release {} {} --repo . {which} --token-file \"$token_file\"\n",
                    channel.command(),
                    channel.name()
                ),
            )
            .env(
                "CIDR_FORGE_TOKEN",
                &super::package_token(&config.package_secret),
            );
            if let Some(secret) = secret {
                step = step.env("CHANNEL_TOKEN", &format!("${{{{ secrets.{secret} }}}}"));
            }
            step
        };
        publish.steps.push(step);
        jobs.push(publish);
    }

    let name = if several {
        format!("release-{}", program.name)
    } else {
        "release".to_owned()
    };
    let group = format!("ccid-{name}-${{{{ github.ref }}}}");
    let comments = vec![
            "The release of this repository (.ci/release.toml), cut by the release tool. One run holds the whole release:".into(),
            "`upload` makes ONE draft of the exact commit, the platform legs test it on their own runners, `promote` makes it the public release.".into(),
            "Dispatch it on main; that is the one deliberate act. A newer dispatch waits for the run that holds the draft.".into(),
            "Steps that run the repository's code hold no credential; steps that hold one run only our own binary (see docs/pipeline.md).".into(),
    ];
    let wf = Workflow {
        comments,
        name,
        on: vec!["  workflow_dispatch:".into()],
        concurrency: Some((group, false)),
        jobs,
    };
    yaml::emit(marker, &wf)
}

/// The release workflows of `.ci/release.toml`, one per released program.
pub(super) fn render(
    marker: &str,
    config: &Publish,
    programs: &[Program],
) -> Result<BTreeMap<PathBuf, String>> {
    render_with(marker, config, programs, Channel::rendered)
}

/// [`render`] with the channels that have a command named by `rendered` (tests turn the others on).
fn render_with(
    marker: &str,
    config: &Publish,
    programs: &[Program],
    rendered: fn(Channel) -> bool,
) -> Result<BTreeMap<PathBuf, String>> {
    let selected: Vec<&Program> = programs
        .iter()
        .filter(|program| program.is_released())
        .collect();
    if selected.is_empty() {
        return Err(failure(format!(
            "[publish] needs a binary, crate or npm program in {}",
            super::decl::RELEASE_FILE
        )));
    }
    validate(config, &selected, rendered)?;
    let several = selected.len() > 1;
    Ok(selected
        .into_iter()
        .map(|program| {
            (
                path(program, several),
                workflow(marker, config, program, several),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::pipeline::decl::Kind;

    const MARKER: &str = "# Generated by ccid render v1; edit .ci/ccid.toml instead.\n";

    fn all(_: Channel) -> bool {
        true
    }

    fn library() -> Program {
        Program {
            name: "lib".into(),
            kind: Kind::Crate,
            legs: Vec::new(),
            seal: false,
            channels: vec![Channel::Crates, Channel::Jsr, Channel::Aur],
        }
    }

    fn secrets() -> Publish {
        Publish {
            crates_secret: Some("CRATES_TOKEN".into()),
            jsr_secret: Some("JSR_TOKEN".into()),
            aur_secret: Some("AUR_KEY".into()),
            ..Publish::default()
        }
    }

    #[test]
    fn when_the_tool_has_the_commands_each_channel_is_a_job_with_its_own_credential_as_a_file() {
        // The day the release tool has `release publish <channel>`, `Channel::rendered` says so and this is what renders.
        let programs = [library()];
        let files = render_with(MARKER, &secrets(), &programs, all).unwrap();
        let text = files.values().next().unwrap();
        for (job, secret, command) in [
            ("publish-crates", "CRATES_TOKEN", "release publish crates"),
            ("publish-jsr", "JSR_TOKEN", "release publish jsr"),
            ("publish-aur", "AUR_KEY", "release publish aur"),
        ] {
            assert!(
                text.contains(&format!("\n  {job}:\n    needs: [promote]\n")),
                "{job}"
            );
            assert_eq!(text.matches(secret).count(), 1, "{secret}");
            assert!(text.contains(&format!(
                "{command} --repo . --program 'lib' --token-file \"$token_file\""
            )));
        }
        assert!(
            text.contains("unset CHANNEL_TOKEN") && !text.contains("Declared and not rendered")
        );
        // The result obeys the isolation rule, like everything ccid renders.
        crate::render::pipeline::audit::check(text).unwrap();
        // With the real predicate the same table is refused, naming the command the tool lacks: no job that can only fail at run time.
        let error = render_with(MARKER, &secrets(), &programs, Channel::rendered)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("program lib goes to crates, but the release tool has no `release publish crates` yet"),
            "{error}"
        );
        // A channel that renders needs its secret; one that does not needs none.
        let error = render_with(MARKER, &Publish::default(), &programs, all)
            .unwrap_err()
            .to_string();
        assert!(error.contains("[publish] needs crates_secret"), "{error}");
    }
}
