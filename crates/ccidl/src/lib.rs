//! ccid l: the base: shared types and helpers, bounded command execution, fleet data.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, ffi::OsString, fs, io, path::Path, sync::atomic::AtomicBool};

pub const SOURCE_REVISION: &str = env!("CCID_SOURCE_REVISION");

/// What a check reads of git history (`history` in `.ci/ccid.toml`). A check that reads history runs in the job's own
/// checkout, never in a staged copy (a staged copy has no `.git`), so it is never served from the result cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryMode {
    #[default]
    None,
    /// The commits between the push's previous tip and the commit: `CCID_PUSH_BEFORE..HEAD` resolves.
    Push,
    /// The whole history of the commit.
    Full,
}

impl HistoryMode {
    pub fn is_none(&self) -> bool {
        *self == HistoryMode::None
    }
    pub fn is_some(&self) -> bool {
        !self.is_none()
    }
}

impl<'de> Deserialize<'de> for HistoryMode {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Name(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Flag(false) => Ok(HistoryMode::None),
            Raw::Flag(true) => Ok(HistoryMode::Full),
            Raw::Name(name) => match name.as_str() {
                "push" => Ok(HistoryMode::Push),
                "full" => Ok(HistoryMode::Full),
                other => Err(serde::de::Error::custom(format!(
                    "history is true, false, \"push\" or \"full\", not {other:?}"
                ))),
            },
        }
    }
}

impl serde::Serialize for HistoryMode {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            HistoryMode::None => serializer.serialize_bool(false),
            HistoryMode::Push => serializer.serialize_str("push"),
            HistoryMode::Full => serializer.serialize_bool(true),
        }
    }
}

pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub type Environment = BTreeMap<OsString, OsString>;

pub mod copy;
pub mod fleet;
pub mod notices;
pub mod runner;
pub mod tee;
#[doc(hidden)]
pub mod testkit;
#[cfg(all(windows, feature = "windows-experimental"))]
pub mod windows;

pub use runner::Runner;

pub fn failure(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message.into()).into()
}
pub fn event(value: serde_json::Value) {
    println!("{value}");
    append_receipt(&value);
}

/// Optional machine-readable copy of every event, enabled by `CCID_RECEIPT=<file>`.
/// `ccid cached` declares this file as a cached task output, so a result restored
/// from the cache still carries the receipt of the run that produced it.
pub fn append_receipt(value: &serde_json::Value) {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};
    static RECEIPT: OnceLock<Option<Mutex<fs::File>>> = OnceLock::new();
    let file = RECEIPT.get_or_init(|| {
        let path = std::env::var_os("CCID_RECEIPT").filter(|p| !p.is_empty())?;
        let path = Path::new(&path);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = fs::create_dir_all(parent);
        }
        match fs::OpenOptions::new().create(true).append(true).open(path) {
            Ok(file) => Some(Mutex::new(file)),
            Err(error) => {
                eprintln!("ccid: cannot open CCID_RECEIPT {}: {error}", path.display());
                None
            }
        }
    });
    if let Some(file) = file {
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(file, "{value}");
        }
    }
}
pub fn value(environment: &Environment, name: &str) -> Option<String> {
    environment
        .get(&OsString::from(name))
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
}
pub fn set(environment: &mut Environment, name: &str, v: impl Into<OsString>) {
    environment.insert(name.into(), v.into());
}

pub fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

pub fn validate_command(argv: &[String]) -> Result<()> {
    if argv.first().is_none_or(String::is_empty) || argv.iter().any(|arg| arg.contains('\0')) {
        return Err(failure(
            "Commands require a nonempty executable and arguments without NUL bytes",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize, serde::Serialize, Default, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Check {
    pub kind: String,
    pub actions: Option<Vec<String>>,
    pub toolchain: Option<String>,
    pub workspace: bool,
    pub all_features: bool,
    pub all_targets: bool,
    pub release: bool,
    pub features: Vec<String>,
    pub packages: Vec<String>,
    pub exclude: Vec<String>,
    pub test_runner: Option<String>,
    pub mode: Option<String>,
    pub expected_checks: Option<Vec<String>>,
    pub checks: Vec<String>,
    pub manager: Option<String>,
    pub scripts: Option<Vec<String>>,
    pub install: Option<bool>,
    pub commands: Vec<Vec<String>>,
    pub cache_outputs: Vec<String>,
    pub cache_tools: Vec<Vec<String>>,
    pub cache_env: Vec<String>,
    pub cache_commit: bool,
    /// The check computes the same on a runner and elsewhere: a runner may take over a pass made elsewhere. Without it
    /// a runner reuses only what a runner ran.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cache_portable: bool,
    /// The check reads git history (a push range, signatures): `ccid job-run` fetches the full history of the commit
    /// and exports the push's previous tip as `CCID_PUSH_BEFORE` (never part of a key). Such a check is commit-keyed
    /// (`cache_commit = true`) or uncached (`cache = false`), because the range is not a property of the tree.
    /// `true` and `"full"` fetch the whole history of the commit; `"push"` only the commits of the push (`CCID_PUSH_BEFORE..HEAD`).
    #[serde(skip_serializing_if = "HistoryMode::is_none")]
    pub history: HistoryMode,
    pub cache_inputs: Option<Vec<String>>,
    /// Names of the declared `[fixtures.*]` this check runs with; they live for the whole check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<String>,
    /// Provenance `ccid measure-inputs` prints with a measured `cache_inputs`. Only a check that
    /// carries a valid one has its verdict keyed on that read-set (see `narrowing`). It is not
    /// serialized: whether it holds decides the key's scope, it is not a key input itself.
    #[serde(skip_serializing)]
    pub cache_inputs_measured: Option<Measured>,
    pub cache: Option<bool>,
    /// Deterministic checks are pure by default; `false` opts a check that
    /// observes the network or the clock out of result caching. It decides
    /// whether a result is cached, never what the result is, so it is not
    /// serialized into any key.
    #[serde(skip_serializing)]
    pub cache_pure: Option<bool>,
    /// The check reads the release channel's fleet data: its keys include the fleet digest and it refuses to run without fleet data.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fleet: bool,
    /// `kind = "pack"` only: the directory of the crate's `Cargo.toml`, of the npm package's `package.json`, of the
    /// JSR package's `jsr.json`/`deno.json(c)` and of the Python package's `pyproject.toml` that the release packs
    /// (see `pack`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crates: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pypi: Option<String>,
    /// `kind = "ccmp"` only: the cargo binaries the release ships for every platform, built by the `ccmp` library
    /// (see the ccmp check). Serialized only when non-empty, so an existing declaration keeps its exact identity.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<String>,
    /// `kind = "ccmp"` only: the platform -> row id overrides, where the table's own id or alias would not name the
    /// row this release ships (a platform id must not silently change libc). Serialized only when non-empty.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rows: BTreeMap<String, String>,
}
/// Read and validate the manifest header; returns the parsed manifest and its exact bytes.
/// Read a file, naming it in the error: a bare "No such file or directory" says nothing about a manifest that is missing.
pub fn read_named(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|error| failure(format!("cannot read {}: {error}", path.display())))
}

/// Provenance of a measured `cache_inputs`: what `ccid measure-inputs` prints for the check.
///
/// It is manifest data and never part of any key by itself: whether it is still valid decides
/// whether the key narrows (see the module documentation), and the digests it carries are
/// compared against the repository as it is now.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Measured {
    /// The full source revision of the ccid that measured (a released build, never a local one).
    pub tool: String,
    /// SHA-256 of the check's definition as measured (see [`commands_digest`]).
    pub commands: String,
    /// SHA-256 of the `cache_inputs` list the measurement produced (see [`inputs_digest`]), so a
    /// list edited by hand after the measurement is not taken for the measured one.
    pub inputs: String,
    /// SHA-256 of the tree's top-level entry names as measured (see [`layout_digest`]); for a check
    /// that listed the repository root, of the names with their kinds (see `root_listed`).
    pub layout: String,
    /// The day of the measurement, `YYYY-MM-DD` (UTC). Provenance for a reader; it never expires.
    pub date: String,
    /// The check listed the repository root. A listing shows the top-level names and their kinds
    /// (directory, file, link), never a file's content, so it narrows: `layout` then binds every
    /// top-level name together with its kind, and any change to either keys the whole tree.
    /// Flipping this by hand changes which digest `layout` must equal, so it keys the whole tree too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_listed: bool,
}

pub fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `YYYY-MM-DD` with a plausible month and day.
pub fn is_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let text = &value[range];
        text.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
    };
    matches!(
        (number(0..4), number(5..7), number(8..10)),
        (Some(year), Some(month), Some(day))
            if year >= 2000 && (1..=12).contains(&month) && (1..=31).contains(&day)
    )
}

impl Measured {
    /// Whether the provenance is well formed. A released revision is required: a local build
    /// reports `unversioned`, which no one can reproduce.
    pub fn validate(&self) -> Result<()> {
        if !is_hex(&self.tool, 40) {
            return Err(failure(
                "cache_inputs_measured.tool must be the full source revision of a released ccid",
            ));
        }
        if !is_hex(&self.commands, 64) || !is_hex(&self.inputs, 64) || !is_hex(&self.layout, 64) {
            return Err(failure(
                "cache_inputs_measured.commands, .inputs and .layout must be sha256 digests",
            ));
        }
        if !is_date(&self.date) {
            return Err(failure("cache_inputs_measured.date must be YYYY-MM-DD"));
        }
        Ok(())
    }
}

/// The manifest check as cmnp's executor owns it (the two declarations must serialize alike).
///
/// Except for `cache_inputs`, which never reaches it. Its own result cache would narrow by the list, and
/// what it answers is stored under the whole-tree key: a list that is stale, refused, measured before the
/// check was edited, or only guessed would replay the pass of a tree that differs in a file the list does
/// not name. The verdict key is the one place that narrows, by a read-set the run has proven.
pub fn executor_check(check: &Check) -> cmnp::executor::Check {
    cmnp::executor::Check {
        kind: check.kind.clone(),
        actions: check.actions.clone(),
        toolchain: check.toolchain.clone(),
        workspace: check.workspace,
        all_features: check.all_features,
        all_targets: check.all_targets,
        release: check.release,
        features: check.features.clone(),
        packages: check.packages.clone(),
        exclude: check.exclude.clone(),
        test_runner: check.test_runner.clone(),
        mode: check.mode.clone(),
        expected_checks: check.expected_checks.clone(),
        checks: check.checks.clone(),
        manager: check.manager.clone(),
        scripts: check.scripts.clone(),
        install: check.install,
        commands: check.commands.clone(),
        cache_outputs: check.cache_outputs.clone(),
        cache_tools: check.cache_tools.clone(),
        cache_env: check.cache_env.clone(),
        cache_commit: check.cache_commit,
        cache_inputs: None,
        cache: check.cache,
        cache_pure: check.cache_pure,
    }
}

/// `*` and `?` inside one path segment, `**` as a whole segment for any number of segments.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    segments_match(&pattern, &path)
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => {
            !path.is_empty()
                && segment_match(first.as_bytes(), path[0].as_bytes())
                && segments_match(rest, &path[1..])
        }
    }
}

fn segment_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

/// Reporter status prefixes that must never reach repository code, gate
/// commands, or manifest overlays. `CFRG_STATUS_*` is the migrated Argo
/// reporter contract; `CCID_STATUS_*` stays stripped as defensive
/// sanitization of the legacy prefix.
pub fn is_reporter_status_key(key: &str) -> bool {
    key.starts_with("CFRG_STATUS_") || key.starts_with("CCID_STATUS_")
}

/// Reserved identity/status keys a manifest-owned per-job environment must
/// never override. The scheduler/adapter owns these (provenance, tool
/// identity, reporting tokens, target-lock guard), plus the job-owned
/// scratch directory: `execute` assigns `RUNNER_TEMP` to the owned scratch
/// after planning, and the manifest overlay must never undo that ownership.
pub fn reserved_env_key(key: &str) -> bool {
    matches!(
        key,
        "CCID_BIN"
            | "CCID_REVISION"
            | "CHECKS"
            | "CI_COMMIT_SHA"
            | "CI_COMMIT_BRANCH"
            | "CI_REPOSITORY_URL"
            | "RUNNER_TEMP"
    ) || is_reporter_status_key(key)
        || key.starts_with("CCID_TARGET_")
        || key.starts_with("CCID_JOB_")
        || key.starts_with("CCID_PUSH_")
        || key.starts_with("CCID_DEP_")
        || key.starts_with("CCID_TOOL_")
        || key.starts_with("CCID_SECRET_")
        || key.starts_with("CCID_FETCH_KEY_")
}
