//! The jobs of the release workflow: `build` (the release job), `leg` (one platform leg) and `promote`.
//!
//! Each runs in the checkout of the exact commit that `ccid job-run` staged, with the forge's job token
//! in the environment. Nothing here polls: the workflow's `needs` order the jobs.

use super::draft::{self, Draft};
use super::forge::Forge;
use super::{Config, Kind, Plan, SUMS};
use crate::{failure, Result};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

/// The variables that carry a forge credential; the build and seal checks never see them.
const CREDENTIALS: [&str; 5] = [
    "CCID_FORGE_TOKEN",
    "FORGEJO_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "CCID_FORGE_READ_TOKEN_FILE",
];
/// The compile settings every check of a release gets, whatever the job's own environment says, so that the bytes of a
/// release do not depend on the machine that builds them: the same commit gives the same file on a runner slot and on
/// a workstation, and a reviewer's rebuild compares equal. A slot's environment carries `CARGO_INCREMENTAL=1` (incremental
/// compilation cuts the code into other codegen units) and a compiler-cache `RUSTC_WRAPPER` (which rewrites the source
/// paths that end up in the binary); a workstation has neither. The wrappers are set EMPTY, not removed: cargo reads an
/// empty `RUSTC_WORKSPACE_WRAPPER` as a wrapper setting, so empty and unset give different (both deterministic) bytes, and
/// a build "without a wrapper" must always take the empty form. All four spellings are named: the two environment
/// variables and the two `[build]` config keys cargo reads from the environment (`CARGO_BUILD_RUSTC_WRAPPER`,
/// `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER`). Ordinary checks never come here: they keep their incremental and cache settings.
const REPRODUCIBLE_BUILD: [(&str, &str); 5] = [
    ("CARGO_INCREMENTAL", "0"),
    ("RUSTC_WRAPPER", ""),
    ("RUSTC_WORKSPACE_WRAPPER", ""),
    ("CARGO_BUILD_RUSTC_WRAPPER", ""),
    ("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER", ""),
];
/// The commit status that says a commit passed its per-commit checks.
const VERDICT: &str = "ccid/verdict";
/// The branch a release is cut from.
const BRANCH: &str = "main";
/// The seconds a check of a release may run: a release builds everything on a cold cache and cross compiles, so
/// two hours unless the job already allows more.
const CHECK_DEADLINE: u64 = 7_200;

fn check_deadline(current: Option<&str>) -> String {
    current
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(CHECK_DEADLINE, |value| value.max(CHECK_DEADLINE))
        .to_string()
}

/// The last 20 non-empty lines of a failed check run's streamed output (stdout, then stderr),
/// formatted for the failure message; empty when there is nothing to show. The run's output
/// itself streamed to the job log as it was written (see [`crate::tee`]); this repeats its tail.
fn last_lines(tails: &[ccidl::tee::Tail]) -> String {
    ccidl::tee::Tail::combined(tails).prefixed()
}

/// One release of one repository at one commit.
pub struct Job {
    pub repo: PathBuf,
    pub project: String,
    pub config: Config,
    pub plan: Plan,
    pub sha: String,
    /// The release notes carry the security and dependency section (R47): `render_schema = 3`, no fork.
    pub security: bool,
    /// `[security] dependencies` of the manifest: which dependency sentence the notes carry.
    pub dependencies: crate::security::Dependencies,
    /// The gating jobs the preflight proves the commit by — every job of `[verdict] jobs`, else
    /// `verify` — each with the workflow file it declares (none when the manifest declares neither).
    pub gating: Vec<(String, String)>,
}

fn git_head(repo: &Path) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|error| failure(format!("cannot run git: {error}")))?;
    if !output.status.success() {
        return Err(failure(
            "git rev-parse HEAD failed: name the commit with --commit or CI_COMMIT_SHA",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The environment variable that names the product of a manifest with `[release.<product>]` tables.
/// `ccid job-run` sets it for the jobs of a product; a script of a leg inherits it.
pub const PRODUCT_ENV: &str = "CCID_RELEASE_PRODUCT";

/// The release the job works on: the one `[release]`, or the product `CCID_RELEASE_PRODUCT` names.
fn select_config(manifest: &crate::Manifest) -> Result<Config> {
    let releases = manifest
        .release
        .as_ref()
        .ok_or_else(|| failure("the manifest declares no [release]"))?;
    let product = std::env::var(PRODUCT_ENV).ok().filter(|v| !v.is_empty());
    match (product, releases.only()) {
        (Some(product), _) => releases
            .get(Some(&product))
            .cloned()
            .ok_or_else(|| failure(format!("the manifest declares no [release.{product}]"))),
        (None, Some(only)) if only.product.is_none() => Ok(only.clone()),
        (None, _) => Err(failure(format!(
            "the manifest declares release products: name one in {PRODUCT_ENV}"
        ))),
    }
}

impl Job {
    /// The release `repo`'s manifest declares, at `commit` (default `CI_COMMIT_SHA`, else the checkout's HEAD).
    pub fn load(repo: &Path, commit: Option<&str>) -> Result<Job> {
        let (manifest, _) = crate::load_manifest(repo, Path::new(".ci/ccid.toml"))?;
        let config = select_config(&manifest)?;
        config.validate(&manifest)?;
        let version = super::version::read(repo, &config.version)?;
        let sha = match commit {
            Some(commit) => commit.to_owned(),
            None => match std::env::var("CI_COMMIT_SHA")
                .ok()
                .filter(|v| !v.is_empty())
            {
                Some(sha) => sha,
                None => git_head(repo)?,
            },
        };
        if !draft::valid_sha(&sha) {
            return Err(failure(format!("{sha:?} is not a full commit id")));
        }
        Ok(Job {
            repo: repo.to_owned(),
            project: manifest.project.clone(),
            plan: config.plan_here(version)?,
            security: crate::render::security_applies(&manifest),
            dependencies: manifest
                .security
                .as_ref()
                .map(|config| config.dependencies)
                .unwrap_or_default(),
            gating: gating_of(&manifest),
            config,
            sha,
        })
    }

    pub fn public_tag(&self) -> String {
        self.config.public_tag(&self.plan.version)
    }

    /// The tag of this release's draft.
    pub fn draft_tag(&self) -> String {
        draft::tag_of(&self.config.draft_prefix(), &self.sha)
    }

    fn title(&self) -> String {
        format!("{} (draft of {})", self.plan.version, &self.sha[..12])
    }

    /// The body of the release: the notes file when `[release] notes` names one, else one line,
    /// then the security and dependency section (R47) built from the data at the released commit.
    pub fn notes(&self) -> Result<String> {
        let base = self.base_notes()?;
        if !self.security {
            return Ok(base);
        }
        let section = crate::security::release_section(self.dependencies);
        Ok(format!("{}\n\n{section}", base.trim_end()))
    }

    fn base_notes(&self) -> Result<String> {
        match &self.config.notes {
            Some(file) => {
                let text = fs::read_to_string(self.repo.join(file)).map_err(|error| {
                    failure(format!("cannot read the release notes {file}: {error}"))
                })?;
                if text.len() > 65_536 {
                    return Err(failure(format!(
                        "the release notes {file} are longer than 64 KiB"
                    )));
                }
                Ok(text)
            }
            None => Ok(format!(
                "{} {} ({} release), built from {}.",
                self.project, self.plan.version, self.plan.class, self.sha
            )),
        }
    }

    /// What a check of this release sees besides the process environment.
    pub fn environment(&self, dir: &Path) -> Vec<(String, String)> {
        let kind = match self.config.kind {
            Kind::Binary => "binary",
            Kind::Library => "library",
        };
        let exe = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let mut environment = vec![
            ("CCID_RELEASE_DIR".into(), dir.display().to_string()),
            ("CCID_RELEASE_VERSION".into(), self.plan.version.to_string()),
            ("CCID_RELEASE_CLASS".into(), self.plan.class.to_string()),
            ("CCID_RELEASE_KIND".into(), kind.into()),
            ("CCID_RELEASE_COMMIT".into(), self.sha.clone()),
            (
                "CCID_RELEASE_PLATFORMS".into(),
                self.plan.platforms.join(" "),
            ),
            ("CCID_RELEASE_LEGS".into(), self.plan.legs.join(" ")),
            (
                "CCID_RELEASE_MANIFESTS".into(),
                self.config.manifests.join(" "),
            ),
            ("CCID_BIN".into(), exe),
        ];
        environment.extend(
            REPRODUCIBLE_BUILD
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into())),
        );
        environment
    }

    /// Run declared checks (`ccid check`) with the release environment. `true` when they passed.
    fn run_checks(&self, checks: &[String], dir: &Path, credentials: bool) -> Result<bool> {
        let exe = std::env::current_exe()?;
        let mut command = Command::new(exe);
        command
            .current_dir(&self.repo)
            .args(["check", "--repo", "."]);
        for check in checks {
            command.arg("--check").arg(check);
        }
        command.envs(self.environment(dir));
        command.env(
            "CI_TIMEOUT",
            check_deadline(std::env::var("CI_TIMEOUT").ok().as_deref()),
        );
        if !credentials {
            for name in CREDENTIALS {
                command.env_remove(name);
            }
        }
        // The checks' output streams to the job log as it is written (a hung build must leave
        // its output there); a reader thread per stream also keeps its last lines for below.
        let output = ccidl::tee::run_streamed(
            &mut command,
            ccidl::tee::StreamDest::ParentStdout,
            ccidl::tee::StreamDest::ParentStderr,
        )
        .map_err(|error| failure(format!("cannot run the checks {checks:?}: {error}")))?;
        // A reader left behind (a process the checks started still holds their output): the exit
        // status decides either way, but the note belongs on the line below.
        let note = if output.detached {
            " (a process the checks started still holds their output)"
        } else {
            ""
        };
        if !output.status.success() {
            // The child already printed its own reason (e.g. `check seal failed: ...`) to
            // stderr, streamed above; the run's exit code is this flow's 1 by convention (see
            // callers), so the reason is printed here — naming the checks and this exit code,
            // with the streamed output's tail — rather than returned as an error (which main
            // would turn into exit 2).
            let tail = last_lines(&[output.stdout_tail, output.stderr_tail]);
            eprint!(
                "ccid release: the checks {} failed: {}{}{}",
                checks.join(", "),
                output.status,
                note,
                tail
            );
            if !tail.is_empty() {
                eprintln!();
            }
            return Ok(false);
        }
        if output.detached {
            eprintln!(
                "ccid release: the checks {} passed{}",
                checks.join(", "),
                note
            );
        }
        Ok(true)
    }
}

/// Append `key=value` lines to the job's outputs (`$GITHUB_OUTPUT`), when the runner provides the file.
fn outputs(pairs: &[(&str, String)]) {
    let Some(path) = std::env::var_os("GITHUB_OUTPUT").filter(|path| !path.is_empty()) else {
        return;
    };
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
        for (key, value) in pairs {
            let _ = writeln!(file, "{key}={value}");
        }
    }
}

/// A version is released once: no release (draft or public) and no tag may carry it yet.
pub fn version_is_free(forge: &Forge, tag: &str) -> Result<()> {
    if forge.release(tag)?.is_some() {
        return Err(failure(format!(
            "release {tag} exists: a version is released once, raise the version for a new release"
        )));
    }
    if forge.tag_commit(tag)?.is_some() {
        return Err(failure(format!(
            "a tag {tag} exists already: a version is released once"
        )));
    }
    Ok(())
}

fn require_current(forge: &Forge, job: &Job) -> Result<()> {
    let head = forge.branch_head(BRANCH)?;
    if head == job.sha {
        Ok(())
    } else {
        Err(failure(format!(
            "source {} is no longer {BRANCH} (now {head}); the release is refused",
            job.sha
        )))
    }
}

/// Every gating job the preflight proves a commit by, each with the workflow file it declares:
/// every job of `[verdict] jobs`, else `verify` (the selection `ccid render` names) — its name in
/// the forge's run list is the job, its workflow the file. Empty when the manifest declares neither.
fn gating_of(manifest: &crate::Manifest) -> Vec<(String, String)> {
    let names: Vec<String> = match &manifest.verdict {
        Some(verdict) if !verdict.jobs.is_empty() => verdict.jobs.clone(),
        _ if manifest.jobs.contains_key("verify") => vec!["verify".to_owned()],
        _ => return Vec::new(),
    };
    names
        .into_iter()
        .map(|name| {
            let workflow = manifest
                .jobs
                .get(&name)
                .map(|declared| declared.workflow().to_owned())
                .unwrap_or_default();
            (name, format!("{workflow}.yml"))
        })
        .collect()
}

fn gating_jobs(job: &Job) -> Result<Vec<(String, String)>> {
    if job.gating.is_empty() {
        return Err(failure(
            "the manifest declares no verify job and no [verdict] jobs: a release needs the job that proves a commit",
        ));
    }
    Ok(job.gating.clone())
}

/// Whether every gating job is green in the newest finished run of the exact commit, or the reason
/// one is not. The gating jobs of one workflow are read together: the newest finished run of that
/// workflow that reported them decides all of them (a job a run did not report is missing, never
/// green). A repository with an earlier release of this program may not override; a first release
/// without any finished gating run may, and says plainly that it did.
fn require_verify(job: &Job, forge: &Forge, first_release_without_ci: bool) -> Result<()> {
    let gating = gating_jobs(job)?;
    // Group the gating jobs by the workflow file each declares, in declaration order.
    let mut workflows: Vec<(String, Vec<String>)> = Vec::new();
    for (name, file) in &gating {
        match workflows.iter_mut().find(|(held, _)| held == file) {
            Some((_, names)) => names.push(name.clone()),
            None => workflows.push((file.clone(), vec![name.clone()])),
        }
    }
    let mut unseen: Vec<&str> = Vec::new();
    for (workflow_file, names) in &workflows {
        let results = forge.finished_jobs(&job.sha, workflow_file, names)?;
        match results {
            Some((run_id, jobs)) => {
                for wanted in names {
                    let found = jobs.iter().find(|found| &found.job == wanted);
                    match found {
                        Some(found)
                            if found.finished && found.status.as_deref() == Some("success") => {}
                        Some(found) => {
                            let state = found
                                .status
                                .clone()
                                .unwrap_or_else(|| "unfinished".to_owned());
                            let noun = if names.len() == 1 {
                                "verify".to_owned()
                            } else {
                                "gating".to_owned()
                            };
                            return Err(failure(format!(
                                "the {wanted} job of the newest finished {noun} run {run_id} of {} is {state}: a release is made of a commit whose verify is green",
                                job.sha
                            )));
                        }
                        None => {
                            return Err(failure(format!(
                                "the newest finished run {run_id} of {} does not report the {wanted} job: a release is made of a commit whose verify is green",
                                job.sha
                            )));
                        }
                    }
                }
            }
            None => unseen.extend(names.iter().map(String::as_str)),
        }
    }
    if unseen.is_empty() {
        return Ok(());
    }
    let listed = unseen.join(", ");
    if !first_release_without_ci {
        return Err(failure(format!(
            "no finished {listed} run of {} exists: refusing to release a commit CI never saw (rerun verify, or pass --first-release-without-ci for a repository's first release whose Actions came on after the commit)",
            job.sha
        )));
    }
    // One program's prefix: the part before the version in `public_tag` (`v1.2.0` -> `v`,
    // `cli-v1.2.0` -> `cli-v`); another program's and a draft's releases do not count.
    let own = job.public_tag();
    let prefix = own
        .find(|c: char| c.is_ascii_digit())
        .map(|at| &own[..at])
        .unwrap_or("");
    if let Some(tag) = forge.earlier_release(&job.draft_tag(), prefix)? {
        return Err(failure(format!(
            "--first-release-without-ci is refused: the repository already has a release ({tag}); a release without a green verify is only for a first release"
        )));
    }
    eprintln!(
        "ccid release: releasing {} without a finished {listed} run of this commit (--first-release-without-ci; the repository's first release)",
        job.sha
    );
    Ok(())
}

/// Refuse a release that must not start: another source than main, a version already released, a red
/// verdict, or a newest finished verify run of the commit that is not green (or none at all).
pub fn preflight(job: &Job, forge: &Forge, first_release_without_ci: bool) -> Result<()> {
    require_current(forge, job)?;
    version_is_free(forge, &job.public_tag())?;
    if matches!(
        forge.context_status(&job.sha, VERDICT)?.as_deref(),
        Some("failure" | "error")
    ) {
        return Err(failure(format!(
            "the verdict of {} is red ({VERDICT}); a release is made of a green commit",
            job.sha
        )));
    }
    require_verify(job, forge, first_release_without_ci)
}

fn describe(job: &Job) -> String {
    format!(
        "{} {} ({} release) of {}",
        job.project,
        job.plan.version,
        job.plan.class,
        &job.sha[..12]
    )
}

// ---- build -----------------------------------------------------------------------------------------------------

fn collect(dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let names = draft::snapshot(dir)?;
    if names.is_empty() {
        return Err(failure(format!(
            "the build checks left no file in {}: a release is made of the files they leave in $CCID_RELEASE_DIR",
            dir.display()
        )));
    }
    if names.contains_key(SUMS) {
        return Err(failure(format!(
            "the build left a {SUMS}: ccid writes that file itself"
        )));
    }
    Ok(names
        .into_keys()
        .map(|name| {
            let path = dir.join(&name);
            (name, path)
        })
        .collect())
}

/// `ccid release build`: the release job.
pub fn build(repo: &Path, first_release_without_ci: bool) -> Result<ExitCode> {
    let job = Job::load(repo, None)?;
    let forge = Forge::from_env()?;
    eprintln!("ccid release: {}", describe(&job));
    preflight(&job, &forge, first_release_without_ci)?;
    let dir = tempfile::Builder::new().prefix("ccid-release-").tempdir()?;
    if !job.run_checks(&job.config.build, dir.path(), false)? {
        return Ok(ExitCode::from(1));
    }
    let files = collect(dir.path())?;
    let mut draft = Draft::ensure(
        &forge,
        &job.config.draft_prefix(),
        &job.sha,
        &job.title(),
        &job.notes()?,
    )?;
    draft.settle_existing(&files, &job.config)?;
    draft.upload_missing(&files)?;
    for (name, path) in &files {
        let size = fs::metadata(path)?.len();
        // A manifest or a receipt the legs added to may legitimately differ in size (settle_existing judged it).
        let evolves = job.config.manifests.contains(name) || job.config.is_receipt(name);
        let held = draft.release().asset(name).map(|asset| asset.size);
        if held != Some(size) && !(evolves && held.is_some()) {
            return Err(failure(format!(
                "the draft does not hold {name} as it should"
            )));
        }
    }
    eprintln!(
        "ccid release: {} files in the draft {}; platform legs: {}",
        files.len(),
        draft.release().tag_name,
        if job.plan.legs.is_empty() {
            "none".to_owned()
        } else {
            job.plan.legs.join(", ")
        }
    );
    outputs(&[
        ("released", "true".into()),
        ("legs", job.plan.legs.join(" ")),
        ("version", job.plan.version.to_string()),
        ("class", job.plan.class.to_string()),
    ]);
    Ok(ExitCode::SUCCESS)
}

// ---- legs ------------------------------------------------------------------------------------------------------

/// `ccid release leg <os>`: the declared leg check, run on its label against the draft.
pub fn leg(repo: &Path, os: &str) -> Result<ExitCode> {
    let job = Job::load(repo, None)?;
    let check = job
        .config
        .legs
        .get(os)
        .ok_or_else(|| failure(format!("[release] declares no {os} leg")))?
        .clone();
    if !job.plan.legs.contains(&os) {
        eprintln!(
            "ccid release: {} is a {} release: it has no {os} leg",
            job.plan.version, job.plan.class
        );
        return Ok(ExitCode::SUCCESS);
    }
    let forge = Forge::from_env()?;
    let Some(draft) = Draft::find(&forge, &job.config.draft_prefix(), &job.sha)? else {
        return Err(failure(format!(
            "there is no draft {}: the release run has not left one",
            job.draft_tag()
        )));
    };
    if !draft.is_draft() {
        eprintln!(
            "ccid release: {} is public already: nothing is left to run",
            job.draft_tag()
        );
        return Ok(ExitCode::SUCCESS);
    }
    require_current(&forge, &job)?;
    let dir = tempfile::Builder::new()
        .prefix("ccid-release-leg-")
        .tempdir()?;
    Ok(if job.run_checks(&[check], dir.path(), true)? {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

// ---- promote ---------------------------------------------------------------------------------------------------

/// What a seal check may have changed: nothing but the declared manifests (and the sums file).
fn verify_seal(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    manifests: &[String],
) -> Result<()> {
    let free = |name: &str| name == SUMS || manifests.iter().any(|m| m == name);
    for (name, sha) in before {
        match after.get(name) {
            Some(now) if now == sha => {}
            Some(_) if free(name) => {}
            Some(_) => {
                return Err(failure(format!(
                    "the seal checks changed {name}: they may replace the declared manifests only"
                )))
            }
            // The checksum file is derived again by ccid; any other file stays.
            None if name == SUMS => {}
            None => {
                return Err(failure(format!(
                    "the seal checks removed {name}: a release loses no file"
                )))
            }
        }
    }
    for name in after.keys() {
        if !before.contains_key(name) && !free(name) {
            return Err(failure(format!(
                "the seal checks added {name}, which is not a declared manifest"
            )));
        }
    }
    Ok(())
}

/// `ccid release promote`: the draft of this commit becomes the public release `v<version>`.
pub fn promote(repo: &Path) -> Result<ExitCode> {
    let job = Job::load(repo, None)?;
    let forge = Forge::from_env()?;
    let public = job.public_tag();
    eprintln!("ccid release: promoting {}", describe(&job));
    require_current(&forge, &job)?;
    if let Some(release) = forge.release(&public)? {
        // A repeat: it must be this commit's, public and complete.
        if release.draft {
            return Err(failure(format!(
                "release {public} is a draft of another run; nothing is promoted"
            )));
        }
        check_public(&forge, &job, &public)?;
        let work = tempfile::tempdir()?;
        for asset in &release.assets {
            forge.download(asset, &work.path().join(&asset.name))?;
        }
        let held = draft::snapshot(work.path())?;
        let expected = draft::sums_text(&held);
        let sums = fs::read_to_string(work.path().join(SUMS)).unwrap_or_default();
        if sums != expected {
            return Err(failure(format!(
                "the {SUMS} of {public} does not cover its assets"
            )));
        }
        eprintln!("ccid release: {public} is public already");
        return Ok(ExitCode::SUCCESS);
    }
    let mut draft =
        Draft::find(&forge, &job.config.draft_prefix(), &job.sha)?.ok_or_else(|| {
            failure(format!(
                "there is no release {} to promote",
                job.draft_tag()
            ))
        })?;
    draft.require_draft()?;
    let work = tempfile::Builder::new()
        .prefix("ccid-release-seal-")
        .tempdir()?;
    draft.fetch_all(work.path())?;
    // Scratch assets served the legs only: they leave the draft before the seal and the sums see it.
    let scratch: Vec<String> = draft
        .release()
        .assets
        .iter()
        .map(|asset| asset.name.clone())
        .filter(|name| job.config.is_scratch(name))
        .collect();
    for name in &scratch {
        eprintln!("ccid release: removing the scratch asset {name} from the draft");
        draft.delete_asset(name)?;
        fs::remove_file(work.path().join(name))?;
    }
    let before = draft::snapshot(work.path())?;
    if !job.config.seal.is_empty() && !job.run_checks(&job.config.seal, work.path(), false)? {
        eprintln!("ccid release: the seal checks refused the draft; nothing is promoted");
        return Ok(ExitCode::from(1));
    }
    let after = draft::snapshot(work.path())?;
    verify_seal(&before, &after, &job.config.manifests)?;
    for name in &job.config.manifests {
        if after.contains_key(name) && before.get(name) != after.get(name) {
            eprintln!(
                "ccid release: the draft's {name} is not what its evidence says; replacing it"
            );
            draft.put(&work.path().join(name))?;
        }
    }
    // The checksum file covers every asset as it is now, so it comes last.
    let sums = draft::sums_text(&after);
    let sums_path = work.path().join(SUMS);
    fs::write(&sums_path, &sums)?;
    let current = draft::sha256_file(&sums_path)?;
    if before.get(SUMS) != Some(&current) {
        eprintln!("ccid release: writing {SUMS}");
        draft.put(&sums_path)?;
    }
    draft.reload()?;
    let mut expected: BTreeMap<String, u64> = BTreeMap::new();
    for name in after.keys().chain([&SUMS.to_owned()]) {
        expected.insert(name.clone(), fs::metadata(work.path().join(name))?.len());
    }
    let held: BTreeMap<String, u64> = draft
        .release()
        .assets
        .iter()
        .map(|asset| (asset.name.clone(), asset.size))
        .collect();
    if held != expected {
        return Err(failure(
            "the draft does not hold exactly the sealed files; nothing is promoted",
        ));
    }
    version_is_free(&forge, &public)?;
    require_current(&forge, &job)?;
    forge.publish(
        draft.release().id,
        &public,
        &job.plan.version.to_string(),
        &job.notes()?,
    )?;
    check_public(&forge, &job, &public)?;
    eprintln!("ccid release: promoted {} as {public}", job.draft_tag());
    Ok(ExitCode::SUCCESS)
}

/// The public release `tag` is public and its tag names this commit.
fn check_public(forge: &Forge, job: &Job, tag: &str) -> Result<()> {
    let release = forge
        .release(tag)?
        .ok_or_else(|| failure(format!("release {tag} is not there")))?;
    if release.draft {
        return Err(failure(format!("release {tag} is still a draft")));
    }
    match forge.tag_commit(tag)? {
        Some(commit) if commit == job.sha => Ok(()),
        Some(commit) => Err(failure(format!(
            "the tag {tag} names {commit}, not {}",
            job.sha
        ))),
        None => Err(failure(format!("the tag {tag} does not exist"))),
    }
}

// ---- the commands for scripts ----------------------------------------------------------------------------------

/// `ccid release preflight`.
pub fn preflight_command(
    repo: &Path,
    commit: Option<&str>,
    first_release_without_ci: bool,
) -> Result<ExitCode> {
    let job = Job::load(repo, commit)?;
    let forge = Forge::from_env()?;
    preflight(&job, &forge, first_release_without_ci)?;
    println!(
        "{} may proceed. Platforms: {}.",
        describe(&job),
        if job.plan.platforms.is_empty() {
            "none (a library)".to_owned()
        } else {
            job.plan.platforms.join(" ")
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// `ccid release put FILE...`: files into the draft of the commit, added or replaced (a draft only).
pub fn put(repo: &Path, commit: Option<&str>, files: &[PathBuf]) -> Result<ExitCode> {
    let job = Job::load(repo, commit)?;
    let forge = Forge::from_env()?;
    let mut draft = Draft::find(&forge, &job.config.draft_prefix(), &job.sha)?
        .ok_or_else(|| failure(format!("there is no draft {}", job.draft_tag())))?;
    for file in files {
        if file.file_name().and_then(|n| n.to_str()) == Some(SUMS) {
            return Err(failure(format!(
                "{SUMS} is written by ccid release promote"
            )));
        }
        let outcome = draft.put(file)?;
        println!("{}: {outcome:?}", file.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// `ccid release fetch NAME... --into DIR` (no names: every asset).
pub fn fetch(repo: &Path, commit: Option<&str>, names: &[String], into: &Path) -> Result<ExitCode> {
    let job = Job::load(repo, commit)?;
    let forge = Forge::from_env()?;
    let draft = Draft::find(&forge, &job.config.draft_prefix(), &job.sha)?
        .ok_or_else(|| failure(format!("there is no release {}", job.draft_tag())))?;
    fs::create_dir_all(into)?;
    if names.is_empty() {
        draft.fetch_all(into)?;
    }
    for name in names {
        if !super::plain_asset_name(name) {
            return Err(failure(format!("{name:?} is not an asset name")));
        }
        draft.fetch(name, &into.join(name))?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `ccid release discard`: delete the draft of the commit (never a public release).
pub fn discard(repo: &Path, commit: Option<&str>) -> Result<ExitCode> {
    let job = Job::load(repo, commit)?;
    let forge = Forge::from_env()?;
    match Draft::find(&forge, &job.config.draft_prefix(), &job.sha)? {
        Some(draft) => {
            draft.discard()?;
            println!("deleted the draft {}", job.draft_tag());
        }
        None => println!("there is no draft {}", job.draft_tag()),
    }
    Ok(ExitCode::SUCCESS)
}

/// `ccid release sums DIR`: the checksum file of a directory's files, on standard output.
pub fn sums(dir: &Path) -> Result<ExitCode> {
    print!("{}", draft::sums_text(&draft::snapshot(dir)?));
    Ok(ExitCode::SUCCESS)
}

/// `ccid release version` and `ccid release platforms`.
pub fn describe_version(repo: &Path, platforms: bool) -> Result<ExitCode> {
    let (manifest, _) = crate::load_manifest(repo, Path::new(".ci/ccid.toml"))?;
    let config = select_config(&manifest)?;
    config.validate(&manifest)?;
    let plan = config.plan_here(super::version::read(repo, &config.version)?)?;
    if platforms {
        for platform in &plan.platforms {
            println!("{platform}");
        }
    } else {
        println!("{} {}", plan.version, plan.class);
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_seal_may_replace_a_declared_manifest_and_the_sums_only() {
        let manifests = vec!["manifest.json".to_owned()];
        let before = map(&[("a.bin", "1"), ("manifest.json", "2")]);
        assert!(verify_seal(
            &before,
            &map(&[("a.bin", "1"), ("manifest.json", "3")]),
            &manifests
        )
        .is_ok());
        assert!(verify_seal(
            &before,
            &map(&[("a.bin", "1"), ("manifest.json", "2"), (SUMS, "9")]),
            &manifests
        )
        .is_ok());
        let changed = verify_seal(
            &before,
            &map(&[("a.bin", "9"), ("manifest.json", "2")]),
            &manifests,
        );
        assert!(changed.unwrap_err().to_string().contains("changed a.bin"));
        let removed = verify_seal(&before, &map(&[("manifest.json", "2")]), &manifests);
        assert!(removed.unwrap_err().to_string().contains("removed a.bin"));
        let added = verify_seal(
            &before,
            &map(&[("a.bin", "1"), ("manifest.json", "2"), ("x", "1")]),
            &manifests,
        );
        assert!(added.unwrap_err().to_string().contains("added x"));
    }

    #[test]
    fn a_seal_may_delete_the_checksum_file_it_will_not_see_again_but_no_other_file() {
        let manifests = vec!["manifest.json".to_owned()];
        let before = map(&[("a.bin", "1"), ("manifest.json", "2"), (SUMS, "9")]);
        assert!(verify_seal(
            &before,
            &map(&[("a.bin", "1"), ("manifest.json", "2")]),
            &manifests
        )
        .is_ok());
        let manifest = verify_seal(&before, &map(&[("a.bin", "1"), (SUMS, "9")]), &manifests);
        assert!(manifest
            .unwrap_err()
            .to_string()
            .contains("removed manifest.json"));
    }

    #[test]
    fn a_manifest_the_draft_lacks_may_be_added_by_the_seal() {
        let manifests = vec!["manifest.json".to_owned()];
        let before = map(&[("a.bin", "1")]);
        assert!(verify_seal(
            &before,
            &map(&[("a.bin", "1"), ("manifest.json", "2")]),
            &manifests
        )
        .is_ok());
    }

    #[test]
    fn scratch_assets_are_gone_before_the_sums_are_computed() {
        let config: Config = toml::from_str(
            "kind = \"binary\"\nversion = \"Cargo.toml\"\nscratch = [\"macos-tests-*\"]\n",
        )
        .unwrap();
        let mut held = map(&[("a.bin", "1"), ("macos-tests-x86_64.tar.gz", "2")]);
        held.retain(|name, _| !config.is_scratch(name));
        let sums = draft::sums_text(&held);
        assert!(sums.contains("a.bin") && !sums.contains("macos-tests"));
    }

    #[test]
    fn a_release_check_gets_two_hours_or_what_the_job_allows() {
        assert_eq!(check_deadline(None), "7200");
        assert_eq!(check_deadline(Some("2700")), "7200");
        assert_eq!(check_deadline(Some("10000")), "10000");
        assert_eq!(check_deadline(Some("soon")), "7200");
    }

    #[test]
    fn the_last_twenty_lines_of_a_failed_check_are_shown() {
        // The tails a tee of the streamed stdout and stderr kept, combined stdout-then-stderr.
        let tail_of = |lines: &[&str]| {
            let mut tail = ccidl::tee::Tail::new();
            for line in lines {
                tail.push_line(line);
            }
            tail
        };
        let tail = last_lines(&[tail_of(&["out1", "out2"]), tail_of(&["err-final"])]);
        assert_eq!(tail, "\nout1\nout2\nerr-final");
        let many: Vec<String> = (0..30).map(|n| format!("line{n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let tail = last_lines(&[tail_of(&many)]);
        assert!(!tail.contains("line0"), "{tail}");
        assert!(tail.contains("line29"), "{tail}");
        assert!(tail.ends_with("line29"), "{tail}");
        assert_eq!(last_lines(&[ccidl::tee::Tail::new()]), "");
        assert_eq!(last_lines(&[tail_of(&["ok"])]), "\nok");
    }

    #[test]
    fn the_release_never_moves_locks_or_pushes_to_main() {
        // A release builds the committed locks; nothing in this module may push (R48, A2).
        let source = include_str!("flow.rs");
        let code = source.split("#[cfg(test)]").next().unwrap();
        assert!(!code.contains("\"push\""), "the release flow must not push");
        assert!(
            !code.contains("lock-refresh"),
            "the release flow must not refresh locks"
        );
    }
}
