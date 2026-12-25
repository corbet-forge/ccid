//! `ccid release`: the release flow every repository shares (`render_schema = 3`, `[release]`).
//!
//! One workflow run, `release.yml`, holds the whole flow:
//!
//! ```text
//! dispatch on main ─ release (linux) ──┬─ release-windows (windows)  if the version holds Windows
//!                                      ├─ release-macos   (macos)    if the version holds macOS
//!                                      └─ release-promote (linux)    after every leg that ran
//! ```
//!
//! * `release` (`ccid release build`): preflight (a version is released once; the source is main; no red
//!   verdict), the declared build checks into one directory, ONE draft
//!   `build-<commit>` that holds every file, size-checked and resumable.
//! * a leg (`ccid release leg <os>`): the declared leg check runs on that label against the draft and
//!   leaves its evidence there (`ccid release fetch` and `ccid release put`).
//! * `release-promote` (`ccid release promote`): the derived manifests and `SHA256SUMS` are written again
//!   from the complete draft (these are the only files promotion may replace, and only while the release is
//!   a draft), then the draft becomes the public release `v<version>`.
//!
//! The version is read from the repository's version file, the platform set follows from it
//! ([`version`]), and nothing else is a knob. See `docs/release.md`.

pub mod convert;
pub mod draft;
pub mod flow;
pub mod forge;
pub mod tiers;
pub mod version;

use crate::{failure, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf};

/// The only platform every release holds.
pub const BASE_PLATFORM: &str = "linux-x86_64";
/// The legs a release can have, in the order they run.
pub const LEGS: [&str; 2] = ["windows", "macos"];
/// The name of the file that lists the checksum of every other asset.
pub const SUMS: &str = "SHA256SUMS";
/// The draft of a commit is `build-<commit>`; the public release is `v<version>`.
pub const DRAFT_PREFIX: &str = "build-";
/// The jobs of the rendered `release` workflow (planned from `[release]`, never declared).
pub const JOB: &str = "release";
pub const PROMOTE: &str = "release-promote";
/// The workflow all of them belong to.
pub const WORKFLOW: &str = "release";
/// The commands of those jobs (`ccid job-run` turns them into `ccid release ...`).
pub const BUILD_COMMAND: &str = "ccid:release-build";
pub const LEG_COMMAND: &str = "ccid:release-leg";
pub const PROMOTE_COMMAND: &str = "ccid:release-promote";

/// The job that runs the leg of `os` (the single `[release]` form; a product uses [`Config::leg_job`]).
pub fn leg_job(os: &str) -> String {
    format!("release-{os}")
}

/// What a release job of the flow does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Build,
    Promote,
    Leg(&'static str),
}

/// The product names that would make a job name ambiguous.
const RESERVED_PRODUCTS: [&str; 3] = ["promote", "windows", "macos"];

/// A product name: lowercase letters and digits, starting with a letter, and not a word of the job names.
pub fn plain_product(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && name.len() <= 24
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !RESERVED_PRODUCTS.contains(&name)
}

/// Which product and which step a release job name stands for: `release` and `release-promote` and
/// `release-windows` (no product), `release-cli`, `release-cli-promote`, `release-cli-windows` (product `cli`).
pub fn parse_job(name: &str) -> Option<(Option<String>, JobKind)> {
    let rest = name.strip_prefix(JOB)?;
    if rest.is_empty() {
        return Some((None, JobKind::Build));
    }
    let rest = rest.strip_prefix('-')?;
    let (product, step) = match rest.split_once('-') {
        Some((product, step)) => (Some(product), step),
        None => match rest {
            "promote" | "windows" | "macos" => (None, rest),
            product => {
                return plain_product(product).then(|| (Some(product.to_owned()), JobKind::Build))
            }
        },
    };
    if product.is_some_and(|p| !plain_product(p)) {
        return None;
    }
    let kind = match step {
        "promote" => JobKind::Promote,
        os => JobKind::Leg(LEGS.into_iter().find(|leg| *leg == os)?),
    };
    Some((product.map(str::to_owned), kind))
}

/// Which release command a job command stands for: `["release", "build"]`, `["release", "leg", "windows"]`, ...
/// `job` is the job's name (a leg's name carries its operating system).
pub fn command_arguments(command: &[String], job: &str) -> Option<Vec<String>> {
    let [only] = command else { return None };
    let (_, kind) = parse_job(job)?;
    let words: Vec<String> = match (only.as_str(), kind) {
        (BUILD_COMMAND, JobKind::Build) => vec!["release".into(), "build".into()],
        (PROMOTE_COMMAND, JobKind::Promote) => vec!["release".into(), "promote".into()],
        (LEG_COMMAND, JobKind::Leg(os)) => vec!["release".into(), "leg".into(), os.into()],
        _ => return None,
    };
    Some(words)
}

/// The product a release job belongs to (`None` for the single `[release]` form or a job that is not one).
pub fn job_product(job: &str) -> Option<String> {
    parse_job(job).and_then(|(product, _)| product)
}

/// The plan of a release job (`release`, `release-<os>`, `release-promote`, or the same with a product) of a
/// manifest with `[release]`.
pub(crate) fn job_plan(
    manifest: &crate::Manifest,
    name: &str,
) -> Result<Option<crate::jobs::Plan>> {
    let Some((product, kind)) = parse_job(name) else {
        return Ok(None);
    };
    let Some(config) = manifest
        .release
        .as_ref()
        .and_then(|releases| releases.get(product.as_deref()))
    else {
        return Ok(None);
    };
    let (label, command, checks) = match kind {
        JobKind::Build => ("linux", BUILD_COMMAND, config.build.clone()),
        JobKind::Promote => ("linux", PROMOTE_COMMAND, config.seal.clone()),
        JobKind::Leg(os) if config.legs.contains_key(os) => {
            (os, LEG_COMMAND, vec![config.legs[os].clone()])
        }
        JobKind::Leg(_) => return Ok(None),
    };
    // The linux jobs run in the persistent job environment the manifest declares, like every verdict job.
    let runtime = match &manifest.runtime {
        Some(config) if label == "linux" => Some(crate::runtime::Runtime {
            config: config.clone(),
            toolchain: manifest.toolchain.clone(),
        }),
        _ => None,
    };
    Ok(Some(crate::jobs::Plan {
        tools: manifest.tools.clone(),
        fold_portable_paths: None,
        submodules: true,
        job: name.to_owned(),
        scheduler: crate::jobs::Scheduler::Forgejo,
        history: false,
        history_push_only: false,
        history_diff: false,
        checks,
        workflow: config.workflow(),
        command: vec![command.to_owned()],
        push_branches: Vec::new(),
        refresh: None,
        environment: BTreeMap::new(),
        fetch_keys: Vec::new(),
        fetch_tokens: Vec::new(),
        fetch_job_tokens: Vec::new(),
        fetch_rewrites: Vec::new(),
        known_hosts: Vec::new(),
        runs_on: Some(label.to_owned()),
        paths: Vec::new(),
        events: vec!["manual".to_owned()],
        archive_inputs: false,
        siblings: BTreeMap::new(),
        provider: None,
        platform: None,
        timeout_minutes: None,
        runtime,
    }))
}

/// What a release is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Executables for the declared platforms.
    Binary,
    /// Registry packages built once (no platforms, no legs).
    Library,
}

/// The registries a release goes to. Which publisher serves each is platform policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Registry {
    Crates,
    Npm,
    Pypi,
    Aur,
    /// Packed by [`crate::pack`] from its `jsr` key (the tarball `deno publish` uploads); the upload
    /// carries the credential from a file (the `Authorization` header), never a command line.
    Jsr,
}

/// `[release]`: absent means no release surface is rendered.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub kind: Kind,
    /// The version file: `Cargo.toml`, `package.json` or `pyproject.toml` (a path inside the repository).
    pub version: String,
    /// Binary only: every platform a full release holds, `<os>-<arch>`; `linux-x86_64` is required.
    #[serde(default)]
    pub platforms: Vec<String>,
    /// Binary only, the alternative to `platforms`: every platform the product supports, in the release-platforms
    /// catalog's ids (`linux-x64`, `macos-arm64`, ...). Which of them a release builds follows from the version's
    /// level and the catalog's tiers ([`tiers`]); `platforms` is then derived.
    #[serde(default)]
    pub supported: Vec<String>,
    /// The product of `[release.<product>]` (set by the manifest parser; `None` for a plain `[release]`).
    #[serde(skip)]
    pub product: Option<String>,
    /// Checks the release job runs; they leave the release's files in `$CCID_RELEASE_DIR`.
    #[serde(default)]
    pub build: Vec<String>,
    /// Binary only: the check each leg runs on its label, `windows` and `macos`.
    #[serde(default)]
    pub legs: BTreeMap<String, String>,
    /// Checks promotion runs on the complete draft to derive `manifests` (and to refuse a release whose
    /// evidence is incomplete).
    #[serde(default)]
    pub seal: Vec<String>,
    /// The files `seal` derives: the only assets (besides `SHA256SUMS`) promotion may replace.
    #[serde(default)]
    pub manifests: Vec<String>,
    /// Draft-only ("scratch") assets: globs over plain asset file names. They are uploaded and fetched like
    /// any release file, but promotion deletes them from the draft before the seal checks and `SHA256SUMS`.
    #[serde(default)]
    pub scratch: Vec<String>,
    /// Globs over plain asset names of the receipts: evidence that carries the identity of the run that wrote it. A resumed
    /// release (the draft of the commit exists) compares a receipt by `receipt_identity` only, and leaves the receipts of
    /// the legs (which the build never produces) alone.
    #[serde(default)]
    pub receipts: Vec<String>,
    /// The top-level keys of a receipt that name its content (source commit, platform, checksum of the binary); every
    /// other key (run, job, time) is the run's own identity and is ignored when a draft is resumed.
    #[serde(default)]
    pub receipt_identity: Vec<String>,
    #[serde(default)]
    pub registries: Vec<Registry>,
    /// A file of the repository whose text is the body of the release (default: one generated line).
    #[serde(default)]
    pub notes: Option<String>,
}

/// `[release]` (one release, tag `v<version>`) or `[release.<product>]` tables (one release per product, tag
/// `<product>-v<version>`, jobs and workflow named after the product). A table with a `kind` key is the single form.
#[derive(Debug, Clone)]
pub struct Releases(Vec<Config>);

impl Releases {
    /// The release of `product` (`None`: the single `[release]` form).
    pub fn get(&self, product: Option<&str>) -> Option<&Config> {
        self.0
            .iter()
            .find(|config| config.product.as_deref() == product)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Config> {
        self.0.iter()
    }

    /// The only release, when the manifest declares exactly one and it needs no product name.
    pub fn only(&self) -> Option<&Config> {
        match self.0.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Releases {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        use serde::de::Error;
        let value = toml::Value::deserialize(deserializer)?;
        let table = value
            .as_table()
            .ok_or_else(|| D::Error::custom("[release] must be a table"))?;
        if table.contains_key("kind") {
            let config: Config = value.clone().try_into().map_err(D::Error::custom)?;
            return Ok(Releases(vec![config]));
        }
        if table.is_empty() {
            return Err(D::Error::custom("[release] declares no product"));
        }
        let mut products = Vec::new();
        for (name, entry) in table {
            if !plain_product(name) {
                return Err(D::Error::custom(format!(
                    "[release.{name}]: a product name is lowercase letters and digits, starting with a letter (not promote, windows or macos)"
                )));
            }
            let mut config: Config = entry
                .clone()
                .try_into()
                .map_err(|error| D::Error::custom(format!("[release.{name}]: {error}")))?;
            config.product = Some(name.clone());
            products.push(config);
        }
        Ok(Releases(products))
    }
}

/// What one version of one repository releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub version: version::Version,
    pub class: version::Class,
    /// The platforms this release holds (empty for a library).
    pub platforms: Vec<String>,
    /// The legs this release runs, in order.
    pub legs: Vec<&'static str>,
}

fn os_of(platform: &str) -> &str {
    platform.split('-').next().unwrap_or("")
}

fn plain_platform(platform: &str) -> bool {
    let mut parts = platform.splitn(2, '-');
    let (os, arch) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    ["linux", "windows", "macos"].contains(&os)
        && !arch.is_empty()
        && arch
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A file name an asset can carry: plain, never the checksum file (ccid writes that one).
pub fn plain_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

impl Config {
    /// The job that builds the release (and the workflow that holds it).
    pub fn job(&self) -> String {
        match &self.product {
            None => JOB.to_owned(),
            Some(product) => format!("{JOB}-{product}"),
        }
    }

    pub fn workflow(&self) -> String {
        self.job()
    }

    /// The workflow file this release renders.
    pub fn workflow_path(&self) -> String {
        format!(".forgejo/workflows/{}.yml", self.workflow())
    }

    pub fn promote_job(&self) -> String {
        format!("{}-promote", self.job())
    }

    pub fn leg_job(&self, os: &str) -> String {
        match &self.product {
            None => leg_job(os),
            Some(product) => format!("{JOB}-{product}-{os}"),
        }
    }

    /// The prefix of the draft tag: `build-<commit>` or `build-<product>-<commit>`.
    pub fn draft_prefix(&self) -> String {
        match &self.product {
            None => DRAFT_PREFIX.to_owned(),
            Some(product) => format!("{DRAFT_PREFIX}{product}-"),
        }
    }

    /// The tag of the public release: `v<version>` or `<product>-v<version>`.
    pub fn public_tag(&self, version: &dyn std::fmt::Display) -> String {
        match &self.product {
            None => format!("v{version}"),
            Some(product) => format!("{product}-v{version}"),
        }
    }

    /// Every platform a full release can hold, in ccid's vocabulary: `platforms`, or `supported` mapped.
    pub fn declared_platforms(&self) -> Vec<String> {
        if self.supported.is_empty() {
            self.platforms.clone()
        } else {
            self.supported.iter().map(|id| tiers::to_ccid(id)).collect()
        }
    }

    /// The table's own rules, against the manifest's declared checks.
    pub(crate) fn validate(&self, manifest: &crate::Manifest) -> Result<()> {
        version::check_file(&self.version)?;
        if let Some(product) = &self.product {
            if !plain_product(product) {
                return Err(failure(format!(
                    "[release.{product}] is not a product name"
                )));
            }
        }
        for (name, job) in &manifest.jobs {
            let planned = parse_job(name).is_some();
            if planned || job.workflow() == self.workflow() {
                return Err(failure(format!(
                    "[release] plans the jobs release, release-windows, release-macos and release-promote (with a product: release-<product>, release-<product>-promote, ...) and owns the workflow release: [jobs.{name}] cannot be declared (it goes into [release])"
                )));
            }
        }
        let known = |names: &[String], what: &str| -> Result<()> {
            if names.is_empty() {
                return Ok(());
            }
            crate::select_checks(manifest, names)
                .map(|_| ())
                .map_err(|error| failure(format!("[release] {what}: {error}")))
        };
        if self.build.is_empty() {
            return Err(failure(
                "[release] build names the checks that leave the release's files in $CCID_RELEASE_DIR",
            ));
        }
        known(&self.build, "build")?;
        known(&self.seal, "seal")?;
        self.validate_pack(manifest)?;
        if self.seal.is_empty() != self.manifests.is_empty() {
            return Err(failure(
                "[release] seal and manifests go together: seal derives the manifests, and the manifests are what seal may replace",
            ));
        }
        for name in &self.manifests {
            if !plain_asset_name(name) || name == SUMS {
                return Err(failure(format!(
                    "[release] manifests: {name:?} is not a plain asset name (and {SUMS} is written by ccid)"
                )));
            }
        }
        if self.receipts.is_empty() != self.receipt_identity.is_empty() {
            return Err(failure(
                "[release] receipts and receipt_identity go together: the receipts to compare and the keys that name their content",
            ));
        }
        for glob in &self.receipts {
            if glob.is_empty() || glob.contains('/') {
                return Err(failure(format!(
                    "[release] receipts: {glob:?} is not a glob over plain asset names"
                )));
            }
        }
        for glob in &self.scratch {
            if glob.is_empty() || glob.contains('/') {
                return Err(failure(format!(
                    "[release] scratch: {glob:?} is not a glob over plain asset names"
                )));
            }
            for name in self.manifests.iter().map(String::as_str).chain([SUMS]) {
                if self.is_scratch(name) {
                    return Err(failure(format!(
                        "[release] scratch: {glob:?} matches {name:?}, which is a manifest or {SUMS} and ships"
                    )));
                }
            }
        }
        match self.kind {
            Kind::Library => {
                if !self.platforms.is_empty() || !self.supported.is_empty() || !self.legs.is_empty()
                {
                    return Err(failure(
                        "[release] kind = \"library\" has no platforms and no legs: its release is the registry packages, built once",
                    ));
                }
            }
            Kind::Binary => {
                if !self.supported.is_empty() && !self.platforms.is_empty() {
                    return Err(failure(
                        "[release] declares platforms or supported, not both: supported is the tiered form",
                    ));
                }
                let all = self.declared_platforms();
                if all.is_empty() {
                    return Err(failure(
                        "[release] declares no platform (platforms or supported)",
                    ));
                }
                if self.supported.is_empty() && !all.iter().any(|p| p == BASE_PLATFORM) {
                    return Err(failure(format!(
                        "[release] platforms must list {BASE_PLATFORM}: every release holds it"
                    )));
                }
                let mut seen = Vec::new();
                for platform in &all {
                    if !plain_platform(platform) || seen.contains(&platform) {
                        return Err(failure(format!(
                            "[release] platforms: {platform:?} is not a platform (<linux|windows|macos>-<arch>) or is listed twice"
                        )));
                    }
                    seen.push(platform);
                }
                for leg in self.legs.keys() {
                    if !LEGS.contains(&leg.as_str()) {
                        return Err(failure(format!(
                            "[release] legs: {leg:?} is not a leg (windows or macos)"
                        )));
                    }
                }
                for os in LEGS {
                    let platforms = all.iter().any(|p| os_of(p) == os);
                    match (platforms, self.legs.get(os)) {
                        (true, None) => {
                            return Err(failure(format!(
                                "[release] platforms holds a {os} platform: legs.{os} names the check that tests it on the {os} label"
                            )))
                        }
                        (false, Some(_)) => {
                            return Err(failure(format!(
                                "[release] legs.{os} is declared but no platform of {os} is listed"
                            )))
                        }
                        _ => {}
                    }
                }
                let checks: Vec<String> = self.legs.values().cloned().collect();
                known(&checks, "legs")?;
            }
        }
        if let Some(notes) = &self.notes {
            version::check_relative(notes)?;
        }
        Ok(())
    }

    /// The pack check (`kind = "pack"`, [`crate::pack`]) belongs to `build`, is the only one, and packs for exactly the
    /// registries the release publishes to (`aur` is not packed): nothing is packed that is never published, nothing is
    /// published that was never packed.
    fn validate_pack(&self, manifest: &crate::Manifest) -> Result<()> {
        let is_pack = |name: &&String| {
            manifest
                .checks
                .get(*name)
                .is_some_and(|check| check.kind == crate::pack::KIND)
        };
        if let Some(name) = self.seal.iter().chain(self.legs.values()).find(is_pack) {
            return Err(failure(format!(
                "[release] the pack check {name} belongs to build: seal and the legs never pack"
            )));
        }
        let packs: Vec<&String> = self.build.iter().filter(is_pack).collect();
        let pack = match packs.as_slice() {
            [] => return Ok(()),
            [only] => *only,
            _ => {
                return Err(failure(
                    "[release] build names more than one pack check: one pack check names every package",
                ))
            }
        };
        let name = |registry: &Registry| format!("{registry:?}").to_lowercase();
        let packed = crate::pack::registries(&manifest.checks[pack]);
        let published: Vec<Registry> = self
            .registries
            .iter()
            .copied()
            .filter(|registry| !matches!(registry, Registry::Aur))
            .collect();
        if let Some(registry) = packed.iter().find(|r| !published.contains(r)) {
            return Err(failure(format!(
                "[release] the pack check {pack} packs {} but registries does not publish to it (packed, never published)",
                name(registry)
            )));
        }
        if let Some(registry) = published.iter().find(|r| !packed.contains(r)) {
            return Err(failure(format!(
                "[release] registries names {} but the pack check {pack} has no key for it (published, never packed)",
                name(registry)
            )));
        }
        Ok(())
    }

    /// What `version` releases: a patch is `linux-x86_64`, every other version the declared platforms.
    /// Whether `name` is a draft-only asset.
    pub fn is_scratch(&self, name: &str) -> bool {
        self.scratch
            .iter()
            .any(|glob| crate::render::surface::glob_match(glob, name))
    }

    /// Whether `name` is a receipt.
    pub fn is_receipt(&self, name: &str) -> bool {
        self.receipts
            .iter()
            .any(|glob| crate::render::surface::glob_match(glob, name))
    }

    /// What `version` releases. A product with `supported` follows the release-platforms catalog (`tiers`); one with
    /// `platforms` keeps the older rule (a patch is `linux-x86_64` alone, every other version all platforms).
    pub fn plan(&self, version: version::Version, tiers: Option<&tiers::Tiers>) -> Result<Plan> {
        let platforms = match self.kind {
            Kind::Library => Vec::new(),
            Kind::Binary if !self.supported.is_empty() => {
                let tiers = tiers.ok_or_else(|| {
                    failure(
                        "a product that declares `supported` needs the release-platforms catalog",
                    )
                })?;
                let chosen = tiers.select(version.class(), &self.declared_platforms());
                if chosen.is_empty() {
                    return Err(failure(format!(
                        "a {} release of {} builds no platform of the catalog's tiers",
                        version.class(),
                        self.job()
                    )));
                }
                chosen
            }
            Kind::Binary if version.full_set() => self.platforms.clone(),
            Kind::Binary => vec![BASE_PLATFORM.to_owned()],
        };
        let legs = LEGS
            .into_iter()
            .filter(|os| platforms.iter().any(|p| os_of(p) == *os))
            .collect();
        Ok(Plan {
            class: version.class(),
            version,
            platforms,
            legs,
        })
    }

    /// [`Config::plan`] with the catalog loaded when the product needs it.
    pub fn plan_here(&self, version: version::Version) -> Result<Plan> {
        let tiers = if self.supported.is_empty() {
            None
        } else {
            Some(tiers::Tiers::from_env()?)
        };
        self.plan(version, tiers.as_ref())
    }

    /// The legs a full release can have, whatever the version.
    pub fn declared_legs(&self) -> Vec<&'static str> {
        LEGS.into_iter()
            .filter(|os| self.legs.contains_key(*os))
            .collect()
    }
}

/// `ccid release`: the commands behind the rendered release workflow, and for the scripts of a leg.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Print the version the manifest's version file holds and its class (`1.2.0 minor`).
    Version {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Print the platforms this version releases, one per line.
    Platforms {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Refuse a release that must not start: a source that is not main, a version already released, a red verdict, or a commit whose newest finished verify run is not green.
    Preflight {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        commit: Option<String>,
        /// A first release whose commit predates the repository's Actions: proceed with no finished verify run (refused once the repository has an earlier release).
        #[arg(long)]
        first_release_without_ci: bool,
    },
    /// The release job: preflight, the build checks, the draft with every file.
    Build {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        first_release_without_ci: bool,
    },
    /// A platform leg (windows or macos): the declared leg check, run against the draft of this commit.
    Leg {
        /// `windows` or `macos`.
        os: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Put files into the draft of the commit: added, replaced when other bytes are held, or left alone when identical.
    Put {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        commit: Option<String>,
    },
    /// Download assets of the draft of the commit (every asset when none is named).
    Fetch {
        names: Vec<String>,
        #[arg(long)]
        into: PathBuf,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        commit: Option<String>,
    },
    /// Print the SHA256SUMS text of the files of a directory.
    Sums { dir: PathBuf },
    /// Make the draft of this commit the public release: seal, SHA256SUMS, rename.
    Promote {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Delete the draft of the commit (never a public release).
    Discard {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        commit: Option<String>,
    },
    /// Write `.ci/release.toml` for cidr's release flow from `[release]` (F14: the migration; a check
    /// is kept as `ccid check --check <name>`).
    Convert {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// `[<program>/]<platform>=<template>`: a file the build writes for that platform, `{version}` for the version
        /// (repeatable; a platform given several times gets a list).
        #[arg(long)]
        artifact: Vec<String>,
        /// `[<program>/]<platform>=<name>`: a pinned upstream bundle the build ships for that platform, named by its upstream
        /// version, so without `{version}` unless `--upstream-pin` names the file its `{key}`s resolve from (repeatable).
        #[arg(long)]
        upstream: Vec<String>,
        /// `[<program>/]<platform>=<path>`: the pin file of the upstream bundle of that platform; each `{key}` of the
        /// `--upstream` name is resolved from it (at most one per platform).
        #[arg(long)]
        upstream_pin: Vec<String>,
        /// Write `<repo>/.ci/release.toml` instead of printing it (refuses an existing file).
        #[arg(long)]
        write: bool,
    },
}

/// Run one `ccid release` command; the exit code.
pub fn run(command: &Command) -> Result<std::process::ExitCode> {
    // R11: a contributed project's releases are not ours to build, publish or mirror.
    match command {
        Command::Preflight { repo, .. }
        | Command::Build { repo, .. }
        | Command::Leg { repo, .. }
        | Command::Put { repo, .. }
        | Command::Fetch { repo, .. }
        | Command::Promote { repo }
        | Command::Discard { repo, .. } => {
            crate::contributed::refuse_working_copy("release", repo)?
        }
        Command::Version { .. }
        | Command::Platforms { .. }
        | Command::Sums { .. }
        | Command::Convert { .. } => {}
    }
    match command {
        Command::Version { repo } => flow::describe_version(repo, false),
        Command::Platforms { repo } => flow::describe_version(repo, true),
        Command::Preflight {
            repo,
            commit,
            first_release_without_ci,
        } => flow::preflight_command(repo, commit.as_deref(), *first_release_without_ci),
        Command::Build {
            repo,
            first_release_without_ci,
        } => flow::build(repo, *first_release_without_ci),
        Command::Leg { os, repo } => flow::leg(repo, os),
        Command::Put {
            files,
            repo,
            commit,
        } => flow::put(repo, commit.as_deref(), files),
        Command::Fetch {
            names,
            into,
            repo,
            commit,
        } => flow::fetch(repo, commit.as_deref(), names, into),
        Command::Sums { dir } => flow::sums(dir),
        Command::Promote { repo } => flow::promote(repo),
        Command::Discard { repo, commit } => flow::discard(repo, commit.as_deref()),
        Command::Convert {
            repo,
            name,
            artifact,
            upstream,
            upstream_pin,
            write,
        } => convert::run(
            repo,
            name.as_deref(),
            artifact,
            upstream,
            upstream_pin,
            *write,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    const BINARY: &str = "kind = \"binary\"\nversion = \"Cargo.toml\"\n\
        platforms = [\"linux-x86_64\", \"linux-aarch64\", \"macos-x86_64\", \"macos-arm64\", \"windows-x86_64\"]\n\
        build = [\"b\"]\nlegs = { windows = \"w\", macos = \"m\" }\n";

    #[test]
    fn a_patch_holds_linux_alone_and_runs_no_leg() {
        let config = config(BINARY);
        let plan = config
            .plan(version::Version::parse("0.1.1").unwrap(), None)
            .unwrap();
        assert_eq!(plan.platforms, vec![BASE_PLATFORM]);
        assert!(plan.legs.is_empty());
        assert_eq!(plan.class, version::Class::Patch);
    }

    #[test]
    fn a_minor_and_a_major_hold_every_platform_and_both_legs() {
        let config = config(BINARY);
        for text in ["0.1.0", "1.0.0", "3.2.0"] {
            let plan = config
                .plan(version::Version::parse(text).unwrap(), None)
                .unwrap();
            assert_eq!(plan.platforms.len(), 5, "{text}");
            assert_eq!(plan.legs, vec!["windows", "macos"], "{text}");
        }
    }

    #[test]
    fn products_name_their_jobs_workflow_tags_and_drafts() {
        let m = crate::parse_manifest(
            "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.b]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n[release.cli]\nkind = \"binary\"\nversion = \"cli/Cargo.toml\"\nsupported = [\"linux-x64\", \"macos-arm64\"]\nbuild = [\"b\"]\nlegs = { macos = \"b\" }\n\n[release.tui]\nkind = \"binary\"\nversion = \"tui/Cargo.toml\"\nsupported = [\"linux-x64\"]\nbuild = [\"b\"]\n"
                .as_bytes(),
        )
        .unwrap();
        let releases = m.release.as_ref().unwrap();
        let cli = releases.get(Some("cli")).unwrap();
        assert_eq!(cli.job(), "release-cli");
        assert_eq!(cli.promote_job(), "release-cli-promote");
        assert_eq!(cli.leg_job("macos"), "release-cli-macos");
        assert_eq!(cli.workflow_path(), ".forgejo/workflows/release-cli.yml");
        assert_eq!(cli.public_tag(&"0.3.0"), "cli-v0.3.0");
        assert_eq!(cli.draft_prefix(), "build-cli-");
        assert!(releases.get(None).is_none() && releases.only().is_none());
        cli.validate(&m).unwrap();
        releases.get(Some("tui")).unwrap().validate(&m).unwrap();
        let plan = job_plan(&m, "release-cli-macos").unwrap().unwrap();
        assert_eq!(plan.workflow, "release-cli");
        assert!(job_plan(&m, "release-tui-macos").unwrap().is_none());
    }

    #[test]
    fn job_names_parse_with_and_without_a_product() {
        assert_eq!(parse_job("release"), Some((None, JobKind::Build)));
        assert_eq!(parse_job("release-promote"), Some((None, JobKind::Promote)));
        assert_eq!(
            parse_job("release-windows"),
            Some((None, JobKind::Leg("windows")))
        );
        assert_eq!(
            parse_job("release-cli"),
            Some((Some("cli".into()), JobKind::Build))
        );
        assert_eq!(
            parse_job("release-cli-promote"),
            Some((Some("cli".into()), JobKind::Promote))
        );
        assert_eq!(
            parse_job("release-cli-macos"),
            Some((Some("cli".into()), JobKind::Leg("macos")))
        );
        assert_eq!(parse_job("release-cli-bsd"), None);
        assert_eq!(parse_job("verify"), None);
        assert_eq!(job_product("release-tui-promote").as_deref(), Some("tui"));
        assert!(!plain_product("windows") && !plain_product("Cli") && plain_product("cli2"));
    }

    #[test]
    fn a_tiered_product_follows_the_catalog() {
        let tiers = tiers::Tiers::parse(
            "schema = 1\n[tier.vip]\nreleases = [\"patch\", \"minor\", \"major\"]\nplatforms = [\"linux-x64\", \"macos-arm64\"]\n[tier.major]\nreleases = [\"minor\", \"major\"]\nplatforms = [\"windows-x64\"]\n",
        )
        .unwrap();
        let c = config("kind = \"binary\"\nversion = \"Cargo.toml\"\nsupported = [\"linux-x64\", \"macos-arm64\", \"windows-x64\"]\nbuild = [\"b\"]\nlegs = { windows = \"w\", macos = \"m\" }\n");
        let patch = c
            .plan(version::Version::parse("0.2.1").unwrap(), Some(&tiers))
            .unwrap();
        assert_eq!(patch.platforms, vec!["linux-x86_64", "macos-arm64"]);
        assert_eq!(patch.legs, vec!["macos"]);
        let minor = c
            .plan(version::Version::parse("0.3.0").unwrap(), Some(&tiers))
            .unwrap();
        assert_eq!(minor.legs, vec!["windows", "macos"]);
        assert!(c
            .plan(version::Version::parse("0.3.0").unwrap(), None)
            .is_err());
    }

    #[test]
    fn library_products_each_pack_their_own_crate() {
        let m = crate::parse_manifest(
            "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.pack-a]\nkind = \"pack\"\ncrates = \"crates/a\"\n\n[checks.pack-b]\nkind = \"pack\"\ncrates = \"crates/b\"\n\n[release.a]\nkind = \"library\"\nversion = \"crates/a/Cargo.toml\"\nbuild = [\"pack-a\"]\nregistries = [\"crates\"]\n\n[release.b]\nkind = \"library\"\nversion = \"crates/b/Cargo.toml\"\nbuild = [\"pack-b\"]\nregistries = [\"crates\"]\n"
                .as_bytes(),
        )
        .unwrap();
        let releases = m.release.as_ref().unwrap();
        for config in releases.iter() {
            config.validate(&m).unwrap();
        }
        assert_eq!(
            releases.get(Some("b")).unwrap().public_tag(&"0.2.0"),
            "b-v0.2.0"
        );
        assert!(job_plan(&m, "release-a").unwrap().is_some());
        assert!(job_plan(&m, "release-a-promote").unwrap().is_some());
    }

    #[test]
    fn a_library_holds_no_platform_and_runs_no_leg() {
        let config = config("kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\n");
        let plan = config
            .plan(version::Version::parse("1.2.0").unwrap(), None)
            .unwrap();
        assert!(plan.platforms.is_empty() && plan.legs.is_empty());
    }

    #[test]
    fn unknown_keys_are_refused() {
        assert!(toml::from_str::<Config>(
            "kind = \"binary\"\nversion = \"Cargo.toml\"\nknob = 1\n"
        )
        .is_err());
    }

    #[test]
    fn receipts_and_their_identity_keys_go_together() {
        let ok =
            format!("{BINARY}receipts = [\"*.receipt.json\"]\nreceipt_identity = [\"source\"]\n");
        assert!(config(&ok).is_receipt("cv-windows.receipt.json"));
        assert!(!config(&ok).is_receipt("manifest.json"));
        let m = crate::parse_manifest(
            "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.pack]\nkind = \"pack\"\ncrates = \".\"\n\n[release]\nkind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\"]\nreceipts = [\"*.json\"]\n"
            .as_bytes(),
        )
        .unwrap();
        assert!(validated(&m).is_err());
    }

    #[test]
    fn scratch_globs_parse_and_match_plain_names() {
        let c = config(&format!("{BINARY}scratch = [\"macos-tests-*\"]\n"));
        assert!(c.is_scratch("macos-tests-x86_64.tar.gz"));
        assert!(!c.is_scratch("ccvl-macos-x86_64"));
    }

    #[test]
    fn a_scratch_glob_may_not_match_a_manifest_or_the_sums() {
        let text = |scratch: &str| {
            let t = format!(
                "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.pack]\nkind = \"pack\"\ncrates = \".\"\n[checks.again]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\n[release]\nkind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nseal = [\"again\"]\nmanifests = [\"m.json\"]\nregistries = [\"crates\"]\nscratch = [{scratch}]\n"
            );
            crate::parse_manifest(t.as_bytes())
        };
        for bad in ["\"m.*\"", "\"SHA256*\"", "\"*\"", "\"a/b\""] {
            let m = text(bad).unwrap();
            assert!(validated(&m).is_err(), "{bad}");
        }
        let m = text("\"tests-*\"").unwrap();
        assert!(validated(&m).is_ok());
    }

    fn library(registries: &str, pack: &str, extra: &str) -> crate::Manifest {
        let text = format!(
            "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.pack]\n{pack}\n{extra}\n\
             [release]\nkind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = {registries}\n"
        );
        crate::parse_manifest(text.as_bytes()).unwrap()
    }

    fn validated(manifest: &crate::Manifest) -> Result<()> {
        manifest
            .release
            .as_ref()
            .unwrap()
            .only()
            .unwrap()
            .validate(manifest)
    }

    #[test]
    fn a_pack_check_packs_for_exactly_the_registries_published() {
        let pack = "kind = \"pack\"\ncrates = \".\"\nnpm = \"js\"\npypi = \"py\"";
        assert!(validated(&library("[\"crates\", \"npm\", \"pypi\"]", pack, "")).is_ok());
        // jsr is packed too, from its own key.
        let with_jsr = "kind = \"pack\"\ncrates = \".\"\nnpm = \"js\"\njsr = \"js\"\npypi = \"py\"";
        assert!(validated(&library(
            "[\"crates\", \"npm\", \"jsr\", \"pypi\"]",
            with_jsr,
            ""
        ))
        .is_ok());
        let jsr_never_packed = validated(&library(
            "[\"crates\", \"npm\", \"pypi\", \"jsr\"]",
            pack,
            "",
        ))
        .unwrap_err()
        .to_string();
        assert!(
            jsr_never_packed.contains("jsr") && jsr_never_packed.contains("never packed"),
            "{jsr_never_packed}"
        );
        // aur is not packed: its recipe is not a library package.
        assert!(validated(&library(
            "[\"crates\", \"npm\", \"pypi\", \"aur\"]",
            pack,
            ""
        ))
        .is_ok());
        let published_never_packed = validated(&library(
            "[\"crates\", \"npm\", \"pypi\"]",
            "kind = \"pack\"\ncrates = \".\"",
            "",
        ))
        .unwrap_err()
        .to_string();
        assert!(
            published_never_packed.contains("npm")
                && published_never_packed.contains("never packed"),
            "{published_never_packed}"
        );
        let packed_never_published = validated(&library("[\"crates\"]", pack, ""))
            .unwrap_err()
            .to_string();
        assert!(
            packed_never_published.contains("never published"),
            "{packed_never_published}"
        );
    }

    #[test]
    fn a_pack_check_belongs_to_build_and_is_alone() {
        let pack = "kind = \"pack\"\ncrates = \".\"";
        let sealed = crate::parse_manifest(
            format!(
                "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.pack]\n{pack}\n\n[checks.also]\n{pack}\n\
                 [release]\nkind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\", \"also\"]\nregistries = [\"crates\"]\n"
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(validated(&sealed)
            .unwrap_err()
            .to_string()
            .contains("more than one pack"));
        let in_seal = crate::parse_manifest(
            format!(
                "schema = 1\nproject = \"demo\"\n\n[render]\nrender_schema = 3\n\n[checks.pack]\n{pack}\n\n[checks.seal]\nkind = \"commands\"\ncommands = [[\"true\"]]\n\
                 [checks.again]\n{pack}\n[release]\nkind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nseal = [\"again\"]\nmanifests = [\"m.json\"]\nregistries = [\"crates\"]\n"
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(validated(&in_seal)
            .unwrap_err()
            .to_string()
            .contains("belongs to build"));
    }

    #[test]
    fn registries_are_a_closed_set() {
        let ok = config("kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"p\"]\nregistries = [\"crates\", \"npm\"]\n");
        assert_eq!(ok.registries, vec![Registry::Crates, Registry::Npm]);
        // JSR is a packed registry (its pack key makes the tarball deno publish uploads); the upload
        // carries the credential from a file, published from our side.
        let jsr = config("kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"p\"]\nregistries = [\"crates\", \"jsr\"]\n");
        assert_eq!(jsr.registries, vec![Registry::Crates, Registry::Jsr]);
        // Homebrew is a tap the pipeline generates, not a registry of this table.
        assert!(toml::from_str::<Config>(
            "kind = \"library\"\nversion = \"Cargo.toml\"\nregistries = [\"homebrew\"]\n"
        )
        .is_err());
    }
}
