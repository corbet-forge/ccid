#![forbid(unsafe_code)]

use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

/// The shared build profile (profiles/dev.toml) as a cargo config fragment. See the file for why it is config and never CARGO_PROFILE_* environment.
pub const DEV_PROFILE: &str = include_str!("../../../profiles/dev.toml");

pub use ccidl::fleet;
#[cfg(unix)]
pub use ccidl::runner::{terminate, Received, ONE_STOP};
#[cfg(all(windows, feature = "windows-experimental"))]
use ccidl::windows;
pub(crate) use ccidl::{event, failure, read_named, set, strings, validate_command, value};
pub use ccidl::{Check, Environment, HistoryMode, Result, INTERRUPTED, SOURCE_REVISION};

pub mod advisories;
mod cached;
mod cached_outputs;
mod cached_verdict;
#[cfg(unix)]
mod cargo_config;
pub(crate) mod ccmpcheck;
mod checks;
pub mod contributed;
mod dependency;
mod duplicate_runs;
#[cfg(unix)]
pub mod fixture_run;
#[cfg(unix)]
pub mod job_run;
pub mod jobs;
mod narrowing;
mod pack;
mod proof_watch;
mod quick;
pub mod read_set;
pub mod release;
pub mod render;
pub mod render_previous;
pub mod resolve_lock;
mod skips;
pub mod verdict;

// Modules that moved to their letter crates, at their old paths.
use ccidb::cache;
pub use ccidb::check_shell;
pub use ccidb::compile_cache;
pub use ccidb::runtime;
pub use ccidb::rustc_diag;
#[cfg(unix)]
pub use ccidb::toolchain;
pub use ccidb::typescript_cache;
pub use ccidc::content_pins;
pub use ccidc::coverage;
pub use ccidc::first_party;
pub use ccidc::fixtures;
pub use ccidc::portable_paths;
pub use ccidc::wasm_runner;
pub use ccidf::resolver;
use ccidm::kache_metrics;
pub use ccido::retained;
pub use ccidt::float;
pub use ccidt::lock_refresh;
pub use ccidtor::tor;
use ccidv::source;
pub use ccidx::security;
use ccidz::admission;
use ccidz::budget::{self};
use ccidz::heavy_lock;
/// The role of `ccmp-zig`: the `ccmp` library links the running program under that name for its Apple rows.
pub use ccmp::shim as ccmp_shim;

pub use budget::{budget, Budget};
pub use cached::run_cached;
pub use ccidl::Runner;
mod declared_tools;
pub use checks::cargo_commands;
use checks::{cargo_prefix, javascript_commands, nix_check, validate_check};
pub use dependency::resolve_cargo;
pub use quick::run_quick_checks;
use source::safe_relative;
pub use source::{sha256_file, verify_source};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    project: String,
    checks: BTreeMap<String, Check>,
    /// Declared native fixtures a check lists in `fixtures` (docs/fixtures.md). An older ccid
    /// refuses the key.
    #[serde(default)]
    fixtures: BTreeMap<String, fixtures::Fixture>,
    #[serde(default)]
    jobs: BTreeMap<String, jobs::Job>,
    #[serde(default)]
    render: Option<render::Config>,
    /// Opt in to the one rendered check-shell. Presence of the table enables
    /// it; an older ccid (which does not know the key) still parses the
    /// manifest because this struct ignores unknown fields.
    #[serde(default)]
    check_shell: Option<render::CheckShell>,
    /// Retired Crow push fan-out declarations, keyed by local name. Still parsed so that
    /// render refuses them with a message that names the retirement.
    #[serde(default)]
    push_consumer: BTreeMap<String, render::PushConsumer>,
    /// Canonical forge URL of this repository. Accepted for manifests written when the Crow
    /// push adapters baked it; nothing reads it any more.
    #[serde(default)]
    #[allow(dead_code)]
    repository: Option<String>,
    /// How the dependencies are kept safe, for the rendered security text (R47): `dependencies` is
    /// `renovate` (the default), `cargo-deny` or `none`. An older ccid refuses the key.
    #[serde(default)]
    security: Option<security::Config>,
    /// Which jobs gate landing (see `verdict`). Absent: `verify`, if declared.
    #[serde(default)]
    verdict: Option<Verdict>,
    /// Coverage exclusions for the emitted-source gate. Nothing consumes this
    /// field yet: the coverage command reads the same table through a partial
    /// probe so that manifests without a check section keep working. Adding
    /// the key is still a rollout event: an older ccid refuses it because
    /// this struct denies unknown fields.
    #[serde(default)]
    #[allow(dead_code)]
    coverage: Option<coverage::Config>,
    /// Locked content pins checked by `ccid content-pins`.
    #[serde(default)]
    #[allow(dead_code)]
    content_pins: Vec<content_pins::Pin>,
    /// `[portable_paths]`: the standard file-name check every repository's `verify` job runs (`mode`, default report).
    #[serde(default)]
    portable_paths: Option<portable_paths::Config>,
    /// The release flow (`render_schema = 3`): `ccid release` and the rendered `release.yml`.
    #[serde(default)]
    release: Option<release::Releases>,
    /// The delivery job of `.ci/delivery.toml` (`render_schema` 2 and 3): `.forgejo/workflows/deliver.yml`. An older ccid refuses the key.
    #[serde(default)]
    deliver: Option<render::pipeline::Deliver>,
    /// The release workflow of `.ci/release.toml` (`render_schema` 2 and 3): `.forgejo/workflows/release.yml`. An older ccid refuses the key.
    #[serde(default)]
    publish: Option<render::pipeline::Publish>,
    /// First-party branch and revision rules checked by `ccid first-party`.
    #[serde(default)]
    #[allow(dead_code)]
    first_party: Option<first_party::Config>,
    /// Data for `ccid resolve-lock` (npm lock retention). Absent: defaults.
    #[serde(default)]
    resolve: Option<resolve_lock::Config>,
    /// Advisory exposure policy (see `advisories`): reviewed exceptions,
    /// forbidden crates and transport version floors. Absent: no exceptions.
    #[serde(default)]
    advisories: Option<advisories::Config>,
    /// Public OpenSSH host key lines (`host key-type base64-blob`) trusted by
    /// Forgejo jobs that declare `fetch_keys`. Required (non-empty) when any
    /// job declares `fetch_keys`; host keys are never accepted on first use.
    #[serde(default)]
    known_hosts: Vec<String>,
    /// `[[tools]]`: released programs every job gets on its `PATH` (see `declared_tools`). An older ccid refuses the key.
    #[serde(default)]
    tools: Vec<declared_tools::Tool>,
    /// The persistent job environment `ccid job-run` sets up around the declared checks of a
    /// `ccid:run-declared-checks` job (see `runtime`). Absent: the job runs as before.
    #[serde(default)]
    runtime: Option<runtime::Config>,
    /// What the job runtime's Rust toolchain needs besides stable (see `runtime`).
    #[serde(default)]
    toolchain: Option<runtime::ToolchainConfig>,
    /// `[surface]`: what `render_schema = 3` cannot know about the repository's CI files (`render::surface`).
    #[serde(default)]
    surface: Option<render::surface::Config>,
}

impl Manifest {
    /// Every manifest string that may name a repository file: the argv of checks and jobs, the cache
    /// inputs, outputs and tool probes, and job environment values.
    fn named_strings(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for check in self.checks.values() {
            out.extend(check.commands.iter().flatten().map(String::as_str));
            out.extend(check.cache_tools.iter().flatten().map(String::as_str));
            out.extend(check.cache_outputs.iter().map(String::as_str));
            out.extend(check.cache_inputs.iter().flatten().map(String::as_str));
        }
        for job in self.jobs.values() {
            out.extend(job.named_strings());
        }
        out
    }

    /// The declared cache input globs: the files a check reads.
    fn input_globs(&self) -> Vec<&str> {
        self.checks
            .values()
            .flat_map(|check| check.cache_inputs.iter().flatten().map(String::as_str))
            .collect()
    }
}
/// The jobs whose success is the commit's aggregated verdict; every other job
/// (release, publish, scheduled gates) reports under its own non-gating context.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    jobs: Vec<String>,
}

fn load_manifest(root: &Path, manifest: &Path) -> Result<(Manifest, Vec<u8>)> {
    let bytes = read_named(&root.join(manifest))?;
    let parsed = parse_manifest(&bytes)?;
    Ok((parsed, bytes))
}

/// Whether a check runs `ccid coverage run`.
pub(crate) fn runs_coverage(check: &Check) -> bool {
    let command = ["ccid", "coverage", "run"].map(String::from);
    check
        .commands
        .iter()
        .any(|words| words.starts_with(&command))
}

/// Whether `[coverage]` names the diff gate.
pub(crate) fn has_diff_gate(manifest: &Manifest) -> bool {
    manifest
        .coverage
        .as_ref()
        .and_then(|config| config.gate_order().ok())
        .is_some_and(|gates| gates.contains(&coverage::Gate::Diff))
}

/// Parse and validate manifest bytes (the body of [`load_manifest`]).
fn parse_manifest(bytes: &[u8]) -> Result<Manifest> {
    let mut parsed: Manifest = toml::from_str(std::str::from_utf8(bytes)?)?;
    // `fleet = true` keys the fleet digest through the existing cache_env path (verdict store and moon).
    fleet::normalise(&mut parsed.checks)?;
    fixtures::validate(&parsed.fixtures, &parsed.checks)?;
    for (name, check) in &parsed.checks {
        if check.history.is_some() && !check.cache_commit && check.cache != Some(false) {
            return Err(failure(format!(
                "check {name} declares history = true: it must also declare cache_commit = true or cache = false (a history result is not a property of the tree)"
            )));
        }
    }
    // The diff gate judges what a push changed, so its checkout needs the commit before the push.
    let runs = parsed.checks.values().filter(|check| runs_coverage(check));
    let histories: Vec<bool> = runs.map(|check| !check.history.is_none()).collect();
    if has_diff_gate(&parsed) && (histories.is_empty() || histories.contains(&false)) {
        return Err(failure(
            "the diff coverage gate needs a check with history = \"push\" running ccid coverage run: declare history on that check so the checkout deepens to the commit before the push",
        ));
    }
    runtime::validate(parsed.runtime.as_ref(), parsed.toolchain.as_ref())?;
    jobs::validate_known_hosts(&parsed.known_hosts)?;
    declared_tools::validate(&parsed.tools)?;
    add_standard_checks(&mut parsed)?;
    let slug = &parsed.project;
    if parsed.schema != 1
        || slug.is_empty()
        || !slug.as_bytes()[0].is_ascii_alphanumeric()
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err(failure(
            "Manifest requires schema=1 and a plain project slug",
        ));
    }
    Ok(parsed)
}

/// The standard checks every repository runs without declaring them: today `portable-paths`, joined to the `verify` job
/// (when it runs the declared checks). A check of the same name the repository declares itself wins; `[portable_paths]
/// mode = "enforce"` makes it fail the job, the default `report` never does.
fn add_standard_checks(manifest: &mut Manifest) -> Result<()> {
    // Only the repositories on the central channel (`render_schema` 2 and 3) get a check they did not declare;
    // a repository that pins its own ccid (no schema) keeps rendering byte for byte as before.
    let schema = manifest
        .render
        .as_ref()
        .and_then(|render| render.render_schema);
    if !matches!(schema, Some(2 | 3)) || manifest.checks.contains_key(portable_paths::CHECK) {
        return Ok(());
    }
    if manifest
        .jobs
        .get("verify")
        .is_some_and(|job| job.names_check(portable_paths::CHECK))
    {
        return Ok(());
    }
    let mode = manifest
        .portable_paths
        .as_ref()
        .map(|config| config.mode.as_str())
        .unwrap_or("report");
    if !matches!(mode, "report" | "enforce") {
        return Err(failure(
            "[portable_paths] mode is \"report\" or \"enforce\"",
        ));
    }
    // This very binary runs the check: the job's environment names it in CCID_BIN (a PATH need not hold a ccid), and the
    // command stays the same text for every binary, so the rendered adapters do not depend on where ccid lives.
    // Report mode never fails the job, not even when ccid cannot be started (a job without CCID_BIN or a PATH ccid).
    let script = if mode == "report" {
        "\\\"${CCID_BIN:-ccid}\\\" portable-paths --mode report || echo \\\"portable-paths: not run (report mode never fails the job)\\\" >&2; exit 0"
    } else {
        "exec \\\"${CCID_BIN:-ccid}\\\" portable-paths --mode enforce"
    };
    let check: Check = toml::from_str(&format!(
        "kind = \"commands\"\ncache = false\ncommands = [[\"/bin/sh\", \"-c\", \"{script}\"]]\n"
    ))?;
    manifest
        .checks
        .insert(portable_paths::CHECK.to_owned(), check);
    // It joins the `verify` job when that job runs the declared checks; otherwise (a job with its own command) the
    // check is a small job of its own, with its own workflow, which never archives flake inputs.
    match manifest.jobs.get_mut("verify") {
        Some(job) if job.runs_declared_checks() => job.add_check(portable_paths::CHECK),
        // A verify job with its own command (moon, a script): the standard check runs inside it, after the command (job-run), in one checkout and one slot. A second job doubled the
        // checkouts and slots of every pull request (2026-11-23: 150 Renovate pull requests, srv load 162).
        Some(job) if job.is_forgejo_command_job() => job.fold_portable_paths(mode),
        _ => {
            if manifest.jobs.contains_key(portable_paths::CHECK) {
                return Ok(());
            }
            let job: jobs::Job = toml::from_str(
                "scheduler = \"forgejo\"\nchecks = [\"portable-paths\"]\nworkflow = \"portable-paths\"\ncommand = [\"ccid:run-declared-checks\"]\nruns_on = \"linux\"\narchive_inputs = false\n",
            )?;
            manifest.jobs.insert(portable_paths::CHECK.to_owned(), job);
        }
    }
    Ok(())
}

/// Resolve comma-separated selectors to declared check names and validate the
/// complete selection before any check can execute. Planning and execution
/// share the same command builders and static rules.
fn select_checks(manifest: &Manifest, selectors: &[String]) -> Result<Vec<String>> {
    let mut selected = Vec::new();
    for selector in selectors {
        for name in selector.split(',').filter(|s| !s.is_empty()) {
            if !selected.contains(&name.to_owned()) {
                selected.push(name.to_owned());
            }
        }
    }
    if selected.is_empty()
        || selected
            .iter()
            .any(|name| !manifest.checks.contains_key(name))
    {
        return Err(failure("Select one or more declared nonempty check names"));
    }
    for name in &selected {
        validate_check(&manifest.checks[name])
            .map_err(|error| failure(format!("Invalid check {name}: {error}")))?;
    }
    Ok(selected)
}

pub fn run_checks(repo: &Path, manifest: &Path, selectors: &[String], plan: bool) -> Result<()> {
    if let Some(outcome) = proof_watch::supervise() {
        return outcome;
    }
    run_checks_inner(repo, manifest, selectors, plan, CheckContext::default())
}

/// [`run_checks`] in a caller's environment (for example one that carries a float hand-over).
pub(crate) fn run_checks_in(
    repo: &Path,
    manifest: &Path,
    selectors: &[String],
    environment: &Environment,
) -> Result<()> {
    run_checks_inner(
        repo,
        manifest,
        selectors,
        false,
        CheckContext {
            base_environment: Some(environment.clone()),
            ..CheckContext::default()
        },
    )
}

/// The checks of an overlay manifest that lies outside the working copy (`contributed::check`): the direct route
/// only. The result cache keys committed content and writes beside the sources, so the caller removes it from the
/// environment, and an absolute manifest path is read as it is.
pub(crate) fn run_overlay_checks(
    repo: &Path,
    manifest: &Path,
    selectors: &[String],
    plan: bool,
    environment: Environment,
) -> Result<()> {
    run_checks_inner(
        repo,
        manifest,
        selectors,
        plan,
        CheckContext {
            base_environment: Some(environment),
            ..CheckContext::default()
        },
    )
}

pub(crate) fn run_checks_with_environment(
    repo: &Path,
    manifest: &Path,
    selectors: &[String],
    plan: bool,
    environment: Environment,
    verified_commit: &str,
    deadline: Instant,
) -> Result<()> {
    run_checks_inner(
        repo,
        manifest,
        selectors,
        plan,
        CheckContext {
            verified_commit: Some(verified_commit),
            base_environment: Some(environment),
            enclosing_deadline: Some(deadline),
            stable_archive: false,
        },
    )
}

pub fn run_archive_checks(
    archive: &Path,
    digest: &str,
    commit: &str,
    manifest: &Path,
    selectors: &[String],
    plan: bool,
) -> Result<()> {
    safe_relative(manifest)?;
    let mut environment: Environment = std::env::vars_os().collect();
    cache::repository_identity(Path::new("."), &environment, true)?;
    let source = cache::scratch(&mut environment)?;
    verify_source(archive, digest, commit, source.path())?;
    run_checks_inner(
        source.path(),
        manifest,
        selectors,
        plan,
        CheckContext {
            verified_commit: Some(commit),
            stable_archive: true,
            ..CheckContext::default()
        },
    )
}

/// The names that mark a check as run by a release: the release tool's own (`CIDR_RELEASE_DIR`) and
/// its transition alias (`CCID_RELEASE_DIR`, F14).
const RELEASE_MARKS: [&str; 2] = ["CIDR_RELEASE_DIR", "CCID_RELEASE_DIR"];

fn is_release_run(environment: &Environment) -> bool {
    RELEASE_MARKS
        .iter()
        .any(|key| environment.contains_key(std::ffi::OsStr::new(key)))
}

/// A release build runs its checks through `ccid check`, which no job runner stands in front of, so
/// nothing has handed it fleet data (`CCID_FLEET_FILE`). A run the release tool marks gets it as a check
/// job does: `fleet::provide_for_job`, the runner's channel copy else the shim's last fetched one, pinned
/// as the same immutable snapshot, and without a valid copy nothing is added, so whatever reads fleet data
/// (the float of first-party git dependencies among it) fails closed as before. The release shim names the
/// copy it read `CIDR_CHANNEL_FILE`: it stands for `CCID_CHANNEL_FILE` when that is not set. A run not marked
/// as a release, and one whose `CCID_FLEET_FILE` is already named, are left alone.
fn provide_release_fleet(environment: &mut Environment) {
    if !is_release_run(environment) {
        return;
    }
    let mut runner = environment.clone();
    if value(&runner, "CCID_CHANNEL_FILE").is_none() {
        if let Some(copy) = value(&runner, "CIDR_CHANNEL_FILE") {
            set(&mut runner, "CCID_CHANNEL_FILE", copy);
        }
    }
    if let Some(path) = fleet::provide_for_job("check (release run)", &runner, &BTreeMap::new()) {
        set(environment, fleet::FLEET_FILE_ENV, path);
    }
}

#[derive(Default)]
struct CheckContext<'a> {
    verified_commit: Option<&'a str>,
    base_environment: Option<Environment>,
    enclosing_deadline: Option<Instant>,
    stable_archive: bool,
}

fn run_checks_inner(
    repo: &Path,
    manifest: &Path,
    selectors: &[String],
    plan: bool,
    context: CheckContext<'_>,
) -> Result<()> {
    let CheckContext {
        verified_commit,
        base_environment,
        enclosing_deadline,
        stable_archive,
    } = context;
    let archive = verified_commit.is_some();
    let root = repo.canonicalize()?;
    let manifest_path = manifest;
    let (manifest, bytes) = load_manifest(&root, manifest)?;
    let slug = &manifest.project;
    let selected = select_checks(&manifest, selectors)?;
    let mut environment = base_environment.unwrap_or_else(|| std::env::vars_os().collect());
    if let Some(commit) = verified_commit {
        set(&mut environment, "CI_COMMIT_SHA", commit);
    }
    if value(&environment, "CCID_CACHE_REPLAY_ONLY").as_deref() == Some("1") {
        return Err(failure(
            "Completed result unavailable from cache; refusing duplicate computation",
        ));
    }
    let cache_child = value(&environment, "CCID_CACHE_CHILD").as_deref() == Some("1");
    if cache_child {
        // Moon adds task/workspace/run metadata after cmnp filters the parent
        // environment. It is orchestration context, never a check input.
        environment.retain(|key, _| !key.to_string_lossy().starts_with("MOON_"));
    }
    // A run that leaves a receipt may be kept as a pass, and so may one whose caller names a file for skipped tests:
    // what their tests print is watched for skip notices.
    let caller_skips = environment
        .get(std::ffi::OsStr::new(skips::VARIABLE))
        .cloned();
    let watching =
        caller_skips.is_some() || environment.contains_key(std::ffi::OsStr::new("CCID_RECEIPT"));
    // ccid records its receipt from the process environment. Checked
    // programs must not inherit it: nested command libraries could write
    // generated receipt files into the otherwise immutable source tree.
    for key in [
        "CCID_RECEIPT",
        "CCID_TOOL_IDENTITY",
        "CCID_CACHE_CHILD",
        "CCID_CACHE_REPLAY_ONLY",
        skips::VARIABLE,
    ] {
        environment.remove(std::ffi::OsStr::new(key));
    }
    // Never for the commands: what they start would announce itself in this run's place.
    let proving = proof_watch::take(&mut environment);
    provide_release_fleet(&mut environment);
    // Before any key is computed or any check runs: a `fleet = true` check fails closed without
    // fleet data, and every key of this selection sees the digest of the data it will read.
    fleet::bind_selection(&manifest.checks, &selected, &mut environment, cache_child)?;
    // Before any key is computed or any check runs: float the first-party branch-tracking git
    // dependencies in a copy (never in this checkout), or verify the float an enclosing run
    // handed over. Cached checks key it; every check runs in a staged copy that builds it.
    let float = if plan {
        None
    } else {
        float::establish(&root, &mut environment, cache_child)?
    };
    // The environment of an inner run, which tells the same caller.
    let telling = |mut inner: Environment| {
        if let Some(file) = &caller_skips {
            inner.insert(skips::VARIABLE.into(), file.clone());
        }
        inner
    };
    if !cache_child && value(&environment, "CCID_RESULT_CACHE").is_some() {
        let requested = Instant::now()
            .checked_add(Duration::from_secs(budget(&environment)?.timeout))
            .ok_or_else(|| failure("Check deadline is out of range"))?;
        let deadline = enclosing_deadline.map_or(requested, |limit| limit.min(requested));
        let mut measurements: Vec<serde_json::Value> = Vec::new();
        let mut bypassed = Vec::new();
        // All entrypoints (archive, manual jobs, push and direct checks) converge
        // here, before taking the Cargo target lock. Cache misses re-enter once.
        for name in &selected {
            let remaining = deadline.saturating_duration_since(Instant::now()).as_secs();
            if remaining == 0 {
                return Err(failure("Check deadline expired before cache transaction"));
            }
            set(&mut environment, "CI_TIMEOUT", remaining.to_string());
            let check = &manifest.checks[name];
            if checks::cache_eligible(check) {
                cached::run_cached_with_environment(
                    repo,
                    manifest_path,
                    std::slice::from_ref(name),
                    plan,
                    false,
                    false,
                    telling(environment.clone()),
                )?;
                if !plan {
                    let metrics: serde_json::Value =
                        serde_json::from_slice(&fs::read(root.join(".ccid/cache-metrics.json"))?)?;
                    measurements.extend(
                        metrics["checks"]
                            .as_array()
                            .ok_or_else(|| failure("Missing check cache measurements"))?
                            .iter()
                            .cloned(),
                    );
                    if let Some(items) = metrics["bypassed"].as_array() {
                        bypassed.extend(
                            items
                                .iter()
                                .filter_map(|item| item["check"].as_str())
                                .map(str::to_owned),
                        );
                    }
                }
            } else {
                bypassed.push(name.clone());
                event(
                    json!({"event":"cache-bypass","check":name,"reason":"check opts out of result caching or its kind is not cacheable"}),
                );
                let mut direct = environment.clone();
                direct.remove(std::ffi::OsStr::new("CCID_RESULT_CACHE"));
                run_checks_inner(
                    repo,
                    manifest_path,
                    std::slice::from_ref(name),
                    plan,
                    CheckContext {
                        verified_commit,
                        base_environment: Some(telling(direct)),
                        enclosing_deadline: Some(deadline),
                        stable_archive,
                    },
                )?;
            }
        }
        if !plan {
            let hits = measurements
                .iter()
                .filter(|check| check["computed"] == 0)
                .count();
            let requests = measurements.len();
            let summary = json!({"event":"cache-selection","checks":measurements,"bypassed":bypassed,"result":{"hits":hits,"requests":requests,"hit_rate":if requests == 0 { None } else { Some(hits as f64 / requests as f64) }},"compile":null,"nix_eval":null,"fetch":null});
            fs::create_dir_all(root.join(".ccid"))?;
            fs::write(
                root.join(".ccid/cache-metrics.json"),
                serde_json::to_vec_pretty(&summary)?,
            )?;
            event(summary);
        }
        return Ok(());
    }
    if let Some(commit) = verified_commit {
        set(&mut environment, "CI_COMMIT_SHA", commit);
    }
    let resources = budget(&environment)?;
    let requested_deadline = Instant::now()
        .checked_add(Duration::from_secs(resources.timeout))
        .ok_or_else(|| failure("Check deadline is out of range"))?;
    let deadline = enclosing_deadline.map_or(requested_deadline, |deadline| {
        deadline.min(requested_deadline)
    });
    let linker = value(&environment, "CI_LINKER").unwrap_or_else(|| "system".into());
    if !["system", "mold"].contains(&linker.as_str()) {
        return Err(failure("CI_LINKER must be system or mold"));
    }
    let identity = cache::repository_identity(&root, &environment, archive)?;
    // Caller-declared compiler environment remains semantic. Only our own
    // storage routing may move to Cargo's CLI, outside rustc/sccache env keys.
    let caller_target = value(&environment, "CARGO_TARGET_DIR").is_some()
        || value(&environment, "CARGO_BUILD_TARGET_DIR").is_some();
    let target = cache::target_directory(&root, &identity, &environment)?;
    event(
        json!({"event":"plan", "project":slug,"checks":selected,"budget":resources,"linker_request":linker,"repository":identity,"target_directory":target,"source_commit":value(&environment,"CI_COMMIT_SHA"),"manifest_sha256":format!("{:x}",Sha256::digest(&bytes)),"tool_revision":SOURCE_REVISION}),
    );
    if plan {
        return Ok(());
    }
    if cfg!(all(windows, not(feature = "windows-experimental"))) {
        return Err(failure("Windows check execution requires an experimental native build; process-tree cancellation remains unverified"));
    }
    // A target directory the caller named is that directory, waited for; the derived one is a pool, so
    // concurrent checks of one repository each get an instance instead of waiting for each other.
    let (target, lock) = if caller_target {
        cache::lock_target(&target, deadline)?
    } else {
        let (target, lock, instance) = cache::lock_target_pool(&target)?;
        if instance > 0 {
            event(json!({"event":"target-instance","instance":instance,"target_directory":target}));
        }
        (target, lock)
    };
    admission::admit(&mut environment)?;
    let resources = budget(&environment)?;
    set(
        &mut environment,
        "CARGO_BUILD_JOBS",
        resources.jobs.to_string(),
    );
    set(
        &mut environment,
        "RUST_TEST_THREADS",
        resources.test_threads.to_string(),
    );
    set(&mut environment, "CARGO_TARGET_DIR", target.as_os_str());
    // The runner's canonical Rust homes win over whatever the calling script exported: one rustup/cargo home per machine means one toolchain chain and one registry source
    // path, which a compile-cache key contains. The runner names them CCID_RUSTUP_HOME / CCID_CARGO_HOME; a script's own per-repository values become dead weight.
    cache::apply_canonical_rust_homes(&mut environment);
    let nix_config = format!(
        "{}\nmax-jobs = {}\ncores = {}\n",
        value(&environment, "NIX_CONFIG").unwrap_or_default(),
        resources.nix_jobs,
        resources.nix_cores
    );
    set(&mut environment, "NIX_CONFIG", nix_config);
    event(json!({"event":"allocation", "budget":resources}));
    if let Some(build) = value(&environment, "CARGO_BUILD_BUILD_DIR") {
        if root.join(build).canonicalize().ok().as_ref() != Some(&target) {
            return Err(failure("A distinct CARGO_BUILD_BUILD_DIR is unsupported: intermediates must share the locked target directory"));
        }
    }
    set(&mut environment, "CARGO_TARGET_DIR", target.as_os_str());
    set(
        &mut environment,
        "CCID_TARGET_LOCK_HELD",
        target.as_os_str(),
    );
    // The verified archive has no mutable checkout or untracked inputs. Give it
    // a stable canonical path only while holding the actual Cargo target lock.
    // Resolver candidates retain their original path for post-check auditing.
    let output_root = root.clone();
    let stable_cargo = cache_child
        && selected
            .iter()
            .all(|name| manifest.checks[name].kind == "cargo");
    // A floated run builds the resolved locks in the stable staged copy, never in the checkout.
    let floated = float.as_ref().map(|handover| &handover.resolution);
    let toolchain = cache::toolchain(&root, &environment);
    if let Some(folder) = &proving {
        proof_watch::build_in(folder, &target, toolchain.as_deref())?;
    }
    let stable_source = if stable_cargo {
        Some(cache::StableSource::prepare_cached(&root, &target)?)
    } else if stable_archive {
        Some(cache::StableSource::prepare(&root, &target)?)
    } else if floated.is_some() {
        Some(cache::StableSource::prepare_cached(&root, &target)?)
    } else {
        None
    };
    if let (Some(source), Some(resolution)) = (&stable_source, floated) {
        float::stage(&output_root, source.path(), resolution)?;
    }
    float::withhold(&mut environment);
    let root = stable_source
        .as_ref()
        .map_or(root, |source| source.path().to_owned());
    let _stable_scratch = if stable_cargo {
        Some(cache::StableSource::scratch(&target, &mut environment)?)
    } else {
        None
    };
    let _scratch = if stable_cargo {
        None
    } else {
        Some(cache::scratch(&mut environment)?)
    };
    let freshness = if archive || stable_cargo || floated.is_some() {
        Some(cache::Freshness::prepare(&root, &target, &identity)?)
    } else {
        // A local check may compile uncommitted inputs into this same target.
        cache::Freshness::invalidate(&target)?;
        None
    };
    let scratch_for_kache = _stable_scratch
        .as_ref()
        .map(|scratch| scratch.path().to_owned())
        .or_else(|| _scratch.as_ref().map(|scratch| scratch.path().to_owned()));
    let scratch_for_profile = scratch_for_kache.clone();
    // The job's compile-cache metrics are written when the job ends, before the scratch (declared above) goes: declared after it, so it
    // drops first. It needs a sink named by the runner, and never fails the job.
    let _kache_metrics = match scratch_for_kache {
        Some(scratch) => {
            cache::prepare_kache_runtime(&mut environment, &scratch);
            Some(kache_metrics::JobMetrics::new(
                &environment,
                &scratch,
                &selected.join(","),
            ))
        }
        None => None,
    };
    compile_cache::prepare_go(&mut environment);
    let _compiler_cache = compile_cache::CompilerCache::prepare(&root, &mut environment);
    let mut runner = {
        // Resolver pre-step at the common verified-source execution point
        // (covers run_checks, run_archive_checks and Crow/Argo adapters).
        // Runs AFTER Q's central cache routing above and AFTER stable
        // source/scratch setup, so manifest/lock scanning reads checked
        // source and installs config into the environment moved into Runner
        // below, BEFORE any git fetch/check commands. jobs::execute reaches
        // the same helper; the APPLIED marker keeps nested jobs->ccid
        // execution to a single installation. Content identity stays
        // semantic: pure cache keys exclude the selected store/jobdir and
        // per-run metadata (see checks::validate_cached_contract); this only
        // rewrites selected transport for declared inputs.
        let remaining = deadline.saturating_duration_since(Instant::now()).as_secs();
        if remaining > 0 {
            let scratch_path = _stable_scratch
                .as_ref()
                .map(|s| s.path())
                .or(_scratch.as_ref().map(|s| s.path()));
            if let Some(scratch_path) = scratch_path {
                crate::resolver::maybe_prepare_runner_env(
                    &mut environment,
                    &root,
                    scratch_path,
                    &[],
                    remaining,
                )?;
            }
        }
        Runner::until(root, environment, deadline)?
    };
    for name in &selected {
        let check = &manifest.checks[name];
        // Fleet consumers accept the data only inside a check that declared it (and was keyed with it).
        if check.fleet {
            set(&mut runner.environment, fleet::FLEET_KEYED_ENV, "1");
        } else {
            runner
                .environment
                .remove(std::ffi::OsStr::new(fleet::FLEET_KEYED_ENV));
        }
        // The standard portable-paths check starts this very binary: its path is the one thing the check cannot know.
        // A check that a release runs gets it too, as ccid's own release flow gave it: the release tool's own name
        // (`CIDR_RELEASE_DIR`) or its transition alias (`CCID_RELEASE_DIR`, F14) marks the run.
        if name == portable_paths::CHECK || is_release_run(&runner.environment) {
            if let Ok(exe) = std::env::current_exe() {
                set(&mut runner.environment, "CCID_BIN", exe.as_os_str());
            }
        }
        let started = Instant::now();
        event(json!({"event":"check-start","check":name}));
        if let Some(folder) = &proving {
            proof_watch::announce(folder, &runner.root, deadline)?;
        }
        // Declared fixtures live exactly as long as this check (docs/fixtures.md).
        let mut active = fixtures::start(&runner, &manifest.fixtures, &check.fixtures, None)?;
        active.apply(&mut runner.environment);
        let skips_file = skips::file(scratch_for_profile.as_deref().unwrap_or(&target), name);
        if watching {
            skips::begin(&skips_file)?;
            set(
                &mut runner.environment,
                skips::VARIABLE,
                skips_file.as_os_str(),
            );
            // Output is watched on unix only; elsewhere the run cannot say that nothing was skipped.
            runner.notices = cfg!(unix).then(Default::default);
            // libtest and cargo-nextest keep what a passing test prints to themselves: its notice would be lost.
            set(&mut runner.environment, "RUST_TEST_NOCAPTURE", "1");
            set(
                &mut runner.environment,
                "NEXTEST_SUCCESS_OUTPUT",
                "immediate",
            );
        }
        let outcome: Result<()> = (|| -> Result<()> {
            match check.kind.as_str() {
                "cargo" => {
                    let (cargo, rustc) = cargo_prefix(check, &runner)?;
                    let mut commands =
                        cargo_commands(check, &cargo, &resources.test_threads.to_string())?;
                    let mut cargo_environment = runner.environment.clone();
                    if !caller_target {
                        cargo_environment.remove(std::ffi::OsStr::new("CARGO_TARGET_DIR"));
                        // Every compilation action has --locked, before any rustc
                        // argument delimiter. cargo fmt has no target-dir option.
                        for command in &mut commands {
                            if let Some(index) = command.iter().position(|arg| arg == "--locked") {
                                command.splice(
                                    index..index,
                                    ["--target-dir".into(), target.to_string_lossy().into_owned()],
                                );
                            }
                        }
                    }
                    // Incremental compilation for every cargo check (cache::incremental_default); its state is never removed.
                    if let Some(flag) = cache::incremental_default(&cargo_environment) {
                        set(&mut cargo_environment, "CARGO_INCREMENTAL", flag);
                    }
                    // The shared profile as a config file argument, unless the job declares profile settings itself (environment) : one mechanism fleet-wide, see profiles/dev.toml.
                    let declares_profile = cargo_environment
                        .keys()
                        .any(|name| name.to_string_lossy().starts_with("CARGO_PROFILE_"));
                    if !declares_profile {
                        if let Some(scratch) = scratch_for_profile.as_ref() {
                            let file = scratch.join("ccid-dev-profile.toml");
                            if fs::write(&file, DEV_PROFILE).is_ok() {
                                let file = file.to_string_lossy().into_owned();
                                checks::apply_config_file(&mut commands, cargo.len(), &file);
                            }
                        }
                    }
                    let mut cargo_runner =
                        Runner::until(runner.root.clone(), cargo_environment, runner.deadline)?;
                    cargo_runner.notices = runner.notices.clone();
                    runner.run(&rustc, false)?;
                    for command in commands {
                        cargo_runner.run(&command, false)?;
                    }
                }
                "nix" => nix_check(check, &mut runner)?,
                "javascript" => {
                    let mut typescript = None;
                    for (index, command) in javascript_commands(check)?.into_iter().enumerate() {
                        if index == usize::from(check.install.unwrap_or(true)) {
                            typescript = typescript_cache::TypeScriptCache::prepare(&mut runner);
                        }
                        runner.run(&command, false)?;
                    }
                    drop(typescript);
                }
                "commands" => {
                    runner.nix_inventory = None;
                    if check.commands.is_empty() {
                        return Err(failure("Custom command selection is empty"));
                    }
                    for command in &check.commands {
                        runner.run(command, false)?;
                    }
                }
                "pack" => {
                    runner.nix_inventory = None;
                    pack::run(check, &runner)?;
                }
                "ccmp" => {
                    runner.nix_inventory = None;
                    ccmpcheck::run(check, &runner)?;
                }
                _ => return Err(failure(format!("Unknown check kind: {}", check.kind))),
            }
            Ok(())
        })();
        for key in active.names() {
            runner.environment.remove(std::ffi::OsStr::new(&key));
        }
        let stopped = active.stop(&runner);
        outcome.map_err(|error| failure(format!("check {name} failed: {error}")))?;
        stopped.map_err(|error| {
            failure(format!(
                "check {name} failed while stopping its fixtures: {error}"
            ))
        })?;
        // A teardown outlives an interrupt and may pass: the check was interrupted all the same.
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err(failure(format!("check {name} interrupted")));
        }
        let report = skips::report(&skips_file, runner.notices.as_ref());
        if let Some(file) = &caller_skips {
            skips::tell(Path::new(file), name, skips::said(&report).as_deref())?;
        }
        event(json!({
            "event": "check-success",
            "check": name,
            "seconds": started.elapsed().as_secs_f64(),
            "skips": report,
        }));
    }
    if INTERRUPTED.load(Ordering::SeqCst) {
        return Err(failure(
            "Check interrupted before publishing freshness metadata",
        ));
    }
    if let Some(freshness) = freshness {
        // A proving run is still watched: what ccid opened now would count as the check's.
        let watched = proving
            .as_deref()
            .map_or_else(Vec::new, proof_watch::left_out);
        freshness.complete(&watched)?;
    }
    if let Some(resolution) = floated {
        float::report_moved_locks(&runner.root, resolution)?;
    }
    // A staged run's declared outputs are the evidence later steps read in the checkout.
    if stable_cargo || (floated.is_some() && !stable_archive) {
        for name in &selected {
            for output in &manifest.checks[name].cache_outputs {
                safe_relative(Path::new(output))?;
                let source = runner.root.join(output);
                let destination = output_root.join(output);
                if stable_cargo {
                    if !source.is_file() {
                        return Err(failure("Stable Cargo cache outputs must be explicit files"));
                    }
                } else if fs::symlink_metadata(&source).is_err() {
                    // Not produced in the stage: whatever the checkout holds stays as it was.
                    continue;
                }
                copy_output(&source, &destination)?;
            }
        }
    }
    if let Some(toolchain) = &toolchain {
        cache::remember_toolchain(&target, toolchain)?;
    }
    lock.succeeded();
    Ok(())
}

/// Copy one declared output (a file or a directory tree) from a staged run to the checkout.
fn copy_output(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let meta = fs::symlink_metadata(source)?;
    if meta.is_dir() {
        fs::create_dir_all(destination)?;
        for child in fs::read_dir(source)? {
            let child = child?;
            copy_output(&child.path(), &destination.join(child.file_name()))?;
        }
    } else if meta.is_file() {
        ccidl::copy::copy_file(source, destination)?;
    } else {
        return Err(failure(format!(
            "Declared output {} is neither a file nor a directory",
            source.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
