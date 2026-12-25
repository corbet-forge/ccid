//! `[runtime]`: the persistent job environment of a `ccid:run-declared-checks` job.
//!
//! Before this table a repository's jobs ran `.ci/run-cached.sh`: a script that found the
//! runner's persistent state root, took a per-repository lock, put moon, proto and further
//! tools from one nixpkgs pin on `PATH`, took the shared toolchain lock, exported the build
//! environment and then ran `ccid cached` / `ccid check`. With `[runtime]` declared, `ccid
//! job-run` does exactly that around the job's `ccid check`, so the script and its copies go.
//!
//! The state layout is the script's, byte for byte, so persistent state carries over:
//!
//! ```text
//! <CI_CACHE_ROOT or CARGO_HOME>/ccid-cached/<sha256(CI_REPOSITORY_URL)[..24]>/   state, per repository
//!     lock              held SHARED for the whole job (flock); the script's `flock 9` held it exclusive
//!     moon-home/        MOON_HOME
//!     install-bin/      CARGO_INSTALL_ROOT (install_root = true)
//!     release-artifacts/ ARTIFACT_ROOT (unless the runner names one)
//!     <state_env dirs>/
//! <CI_TOOLCHAIN_ROOT or …/ccid-cached/toolchains>/                               shared by all repositories
//!     proto/            PROTO_HOME
//!     install.lock      the shared-first toolchain lock ([toolchain], see `toolchain`)
//! ```
//!
//! What the script did and the runtime does not:
//! - it never creates `.moon/cache/hashes` or `outputs` in the checkout: `ccid cached` links them
//!   into the result cache itself, and a link or directory made by anyone else makes the cached
//!   executor refuse the cache ("belongs to a different coordinator"), so every check ran
//!   uncached;
//! - it prints no tool versions (a check keys its tools through `cache_tools`; a missing tool
//!   fails its check) and guards no check selection (the job's declared checks are the selection).
//!
//! The locks are close-on-exec and are held by this process, which supervises the job command
//! until it exits; the job command and everything it starts do not inherit the lock descriptors,
//! and the kernel drops the locks when this process exits.
//!
//! Concurrent jobs of one repository share its state. The script held the state lock exclusive for
//! the whole job because it linked the checkout's `.moon/cache` into `<state>/moon-cache` (moon has
//! no in-flight merging: two runs of one task both write) and rebuilt directories in the state
//! (`rm -rf` of a venv, `cargo install`) without a lock of their own. The runtime makes no such link
//! (the result cache is `ccid cached`'s, with a lock per content key), and what a job writes into
//! the state is written by tools that lock it themselves (`cargo install` locks its install root;
//! proto and moon fetch plugins as they do into the toolchain root, which every job of every
//! repository already shares). So the runtime takes the lock shared: its jobs run together, and a
//! job of the same repository that still runs a script (exclusive) excludes them and is excluded by
//! them, as before. The paths do not depend on the job, so the result keys of concurrent jobs are
//! equal and the result cache runs a check once for all of them. The Cargo target directory is not
//! state: `ccid check` gives each concurrent check its own instance of it (`cache::lock_target_pool`).
//!
//! The data structures parse on every platform (the manifest is the same everywhere); setting the
//! runtime up is Unix only, like `job-run`.
use crate::{failure, Result};
use serde::Deserialize;
use std::collections::BTreeMap;

/// `[runtime]` in `.ci/ccid.toml`.
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// nixpkgs attribute paths (`"python3"`, `"nodejs_24"`, `"llvmPackages.clang-unwrapped"`)
    /// built at the rendered check-shell's nixpkgs revision and put on `PATH` after moon and
    /// proto, which every runtime gets.
    pub tools: Vec<String>,
    /// `CARGO_INSTALL_ROOT` is the repository's own `<state>/install-bin` and its `bin` is on
    /// `PATH`, so a helper a check installs never lands in the shared cargo home.
    pub install_root: bool,
    /// Further persistent directories of this repository, by variable:
    /// `{ YARN_CACHE_FOLDER = "yarn-cache" }` exports `<state>/yarn-cache`.
    pub state_env: BTreeMap<String, String>,
}

/// `[toolchain]` in `.ci/ccid.toml`: what the job's Rust toolchain needs besides stable with
/// rustfmt and clippy. Read by the job runtime only.
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ToolchainConfig {
    /// nightly with llvm-tools (coverage).
    pub nightly: bool,
    /// `TOOLCHAIN:TARGET` pairs, e.g. `"stable:wasm32-unknown-unknown"`.
    pub targets: Vec<String>,
}

/// The runtime of one job, as declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    pub config: Config,
    pub toolchain: Option<ToolchainConfig>,
}

/// A `[toolchain] targets` entry ending in this opts the job into FreeBSD cross builds (build only: no
/// FreeBSD kernel runs here, so a check for it compiles and links, never tests).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const FREEBSD_SUFFIX: &str = ":x86_64-unknown-freebsd";
/// The nixpkgs cross compiler (clang wrapper over the FreeBSD 15 sysroot), substituted from the binary cache.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const FREEBSD_CC: &str = "pkgsCross.x86_64-freebsd.stdenv.cc";

/// The nixpkgs revision and NAR hash of the rendered check-shell (`crates/ccidmain/src/render/check-shell.nix`).
/// One pin for the shell and the runtime's tools; a test keeps the two equal.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const NIXPKGS_REVISION: &str = "b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const NIXPKGS_NAR_HASH: &str = "sha256-IItrdb7Puk05RqOBWZYFC5X6Wl1sJmCfh5MWVHw5iMM=";

/// The directory an earlier step provisioned runtimes into (`ccid runtime-provision --into`). With it set the
/// runtime never runs nix and installs nothing: it uses what is provisioned there and refuses, naming what is
/// missing, otherwise (a host without the nix daemon, such as the release publish host's build unit).
pub const PROVISIONED_ENV: &str = "CCID_RUNTIME_PROVISIONED";
/// What `ccid runtime-provision --toolchain FILE` provides when given: the exact tools a release record
/// names for the build that produced it, so a later provisioned `runtime-run` hands the command exactly
/// those tools (a rustup toolchain through `RUSTUP_TOOLCHAIN`, a nix store path through its `bin`).
pub const TOOLCHAIN_CAPABILITY: &str = "runtime-toolchain";
/// The nix store directory when `NIX_STORE_DIR` does not name another (as for nix itself).
const NIX_STORE: &str = "/nix/store";
/// What `ccid capabilities` prints about the runtime, one name per line, so a caller can refuse to rely on a mode this
/// ccid lacks instead of failing halfway: `runtime-run` (a command with the `[runtime]` provisioned), `runtime-provision`
/// (the prep command) and `runtime-provisioned` (runtime-run without nix from a directory named by [`PROVISIONED_ENV`]).
#[cfg(unix)]
pub const CAPABILITIES: &[&str] = &[
    "runtime-run",
    "runtime-provision",
    "runtime-provisioned",
    TOOLCHAIN_CAPABILITY,
];
/// Off unix there is no runtime: no capability.
#[cfg(not(unix))]
pub const CAPABILITIES: &[&str] = &[];

/// Tools every runtime provides: `ccid cached` runs checks through moon, and the toolchain
/// lock provisions Rust through proto.
pub(crate) const BASE_TOOLS: [&str; 2] = ["moon", "proto"];

/// Directory names below the state root that the runtime itself uses.
const RESERVED_STATE_DIRS: [&str; 6] = [
    "lock",
    "moon-home",
    "moon-cache",
    "install-bin",
    "release-artifacts",
    "toolchains",
];

/// Variables the runtime sets itself (or the runner owns); `state_env` cannot name them.
fn runtime_variable(name: &str) -> bool {
    matches!(
        name,
        "PATH"
            | "HOME"
            | "PROTO_HOME"
            | "MOON_HOME"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "CARGO_INSTALL_ROOT"
            | "ARTIFACT_ROOT"
            | "SOURCE_SHA256"
            | "TMPDIR"
    ) || name.starts_with("GIT_CONFIG")
        || name.starts_with("CI_")
        || name.starts_with("CCID_")
        || name.starts_with("PROTO_")
        || name.starts_with("RUSTUP_")
        || ccidl::reserved_env_key(name)
}

/// A nixpkgs attribute path: non-empty segments of `[A-Za-z0-9_+-]` joined by `.`.
fn valid_attribute(tool: &str) -> bool {
    !tool.is_empty()
        && tool.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
        })
}

/// Check the declared data before anything runs; `toolchain` alone is refused because nothing
/// else reads it.
pub fn validate(config: Option<&Config>, toolchain: Option<&ToolchainConfig>) -> Result<()> {
    let Some(config) = config else {
        if toolchain.is_some() {
            return Err(failure(
                "[toolchain] is read by the job runtime only: declare [runtime] as well",
            ));
        }
        return Ok(());
    };
    for (index, tool) in config.tools.iter().enumerate() {
        if !valid_attribute(tool) {
            return Err(failure(format!(
                "[runtime] tools must be nixpkgs attribute paths ([A-Za-z0-9_+-] segments joined by .), got {tool:?}"
            )));
        }
        if BASE_TOOLS.contains(&tool.as_str()) {
            return Err(failure(format!(
                "[runtime] tools: {tool} is always provided, do not list it"
            )));
        }
        if config.tools[..index].contains(tool) {
            return Err(failure(format!("[runtime] tools lists {tool} twice")));
        }
    }
    for (name, directory) in &config.state_env {
        let plain_name = name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if !plain_name || runtime_variable(name) {
            return Err(failure(format!(
                "[runtime] state_env cannot set {name:?}: use an uppercase variable the runtime and the runner do not own"
            )));
        }
        let plain_directory = !directory.is_empty()
            && directory != "."
            && directory != ".."
            && directory
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if !plain_directory || RESERVED_STATE_DIRS.contains(&directory.as_str()) {
            return Err(failure(format!(
                "[runtime] state_env {name}: {directory:?} must be one plain directory name the runtime does not use itself"
            )));
        }
    }
    if let Some(toolchain) = toolchain {
        for target in &toolchain.targets {
            let plain = |part: &str| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            };
            match target.split_once(':') {
                Some((toolchain, triple)) if plain(toolchain) && plain(triple) => {}
                _ => {
                    return Err(failure(format!(
                        "[toolchain] targets must be TOOLCHAIN:TARGET, got {target:?}"
                    )))
                }
            }
        }
    }
    Ok(())
}

/// `sha256(repository URL)` as lowercase hex, first 24 characters: the script's
/// `printf '%s' "$CI_REPOSITORY_URL" | sha256sum | cut -c1-24`.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn namespace(repository_url: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(repository_url.as_bytes()))[..24].to_owned()
}

#[cfg(unix)]
pub use setup::{
    parse_tool_source, prepare, provision, provision_with_toolchain, toolchain_provision, Prepared,
    Setup, ToolSource,
};

#[cfg(unix)]
mod setup {
    use super::{
        namespace, Runtime, BASE_TOOLS, FREEBSD_CC, FREEBSD_SUFFIX, NIXPKGS_NAR_HASH,
        NIXPKGS_REVISION, NIX_STORE, PROVISIONED_ENV,
    };
    use crate::{failure, toolchain, Environment, Result};
    use std::{
        collections::BTreeMap,
        ffi::{OsStr, OsString},
        fs::{self, File, OpenOptions, TryLockError},
        io::{self, Read},
        path::{Path, PathBuf},
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const DEFAULT_TIMEOUT_SECONDS: u64 = 2700;
    const POLL: Duration = Duration::from_millis(100);

    /// The job's runtime, set up: the variables to add to the job command and the locks it
    /// must hold until it exits. The lock fields are never read: holding them open is the
    /// lock, and dropping them releases it.
    #[derive(Debug)]
    pub struct Prepared {
        pub environment: BTreeMap<String, String>,
        #[allow(dead_code)]
        state_lock: File,
        #[allow(dead_code)]
        toolchain_lock: Option<toolchain::Held>,
    }

    /// One tool an earlier step provided under `--toolchain`: the source it was given
    /// (`rustup:<toolchain>` or `nix:<store path>`), and for a rustup tool the directory of the
    /// installed exact toolchain. Written to `<dir>/toolchain.json` by `runtime-provision` and
    /// read by a provisioned runtime, which trusts it only as far as it checks it (the store
    /// entry must still be in the store and there, a rustup directory must still be there).
    #[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct ProvidedTool {
        pub(crate) source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub(crate) directory: Option<PathBuf>,
    }

    /// `<dir>/toolchain.json`: what `runtime-provision --toolchain` provided, by tool name.
    #[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct ProvidedToolchain {
        pub(crate) schema: u32,
        pub(crate) tools: BTreeMap<String, ProvidedTool>,
    }

    /// Whether `name` is an exact installable rustup toolchain: `X.Y.Z`, or
    /// `nightly-YYYY-MM-DD` / `beta-YYYY-MM-DD` with a real calendar date. Channel names
    /// (`stable`, `nightly`, `1.98`) are refused: they do not pin a build.
    pub fn exact_rustup_toolchain(name: &str) -> bool {
        let plain_number = |part: &str| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        };
        if let Some((channel, date)) = name.split_once('-') {
            if channel != "nightly" && channel != "beta" {
                return false;
            }
            let mut fields = date.split('-');
            let (Some(year), Some(month), Some(day), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return false;
            };
            if year.len() != 4 || month.len() != 2 || day.len() != 2 {
                return false;
            }
            let (Ok(year), Ok(month), Ok(day)) = (
                year.parse::<u32>(),
                month.parse::<u32>(),
                day.parse::<u32>(),
            ) else {
                return false;
            };
            if !(1..=12).contains(&month) {
                return false;
            }
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            let days = [
                31,
                if leap { 29 } else { 28 },
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
            return (1..=days[(month - 1) as usize]).contains(&day);
        }
        let mut fields = name.split('.');
        matches!(
            (fields.next(), fields.next(), fields.next(), fields.next()),
            (Some(major), Some(minor), Some(patch), None)
                if plain_number(major) && plain_number(minor) && plain_number(patch)
        )
    }

    /// One entry of a toolchain provision file, parsed: a rustup toolchain name, or a nix store path.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ToolSource {
        Rustup(String),
        Nix(PathBuf),
    }

    /// Parse one `tool -> source` entry of a toolchain provision file. The tool name is used as
    /// given; the source must be `rustup:<exact toolchain>` or `nix:<store path>`, either refused
    /// by name otherwise.
    pub fn parse_tool_source(tool: &str, source: &str) -> Result<ToolSource> {
        match source.split_once(':') {
            Some(("rustup", name)) if exact_rustup_toolchain(name) => {
                Ok(ToolSource::Rustup(name.to_owned()))
            }
            Some(("rustup", name)) => Err(failure(format!(
                "[toolchain provision] {tool}: {name:?} is not an exact rustup toolchain (X.Y.Z, nightly-YYYY-MM-DD or beta-YYYY-MM-DD); channel names such as \"stable\" do not pin a build"
            ))),
            Some(("nix", path)) => Ok(ToolSource::Nix(PathBuf::from(path))),
            Some((kind, _)) => Err(failure(format!(
                "[toolchain provision] {tool}: unknown provision source {kind:?} in {source:?}; expected rustup:<toolchain> or nix:<store path>"
            ))),
            None => Err(failure(format!(
                "[toolchain provision] {tool}: {source:?} is not a provision source; expected rustup:<toolchain> or nix:<store path>"
            ))),
        }
    }

    /// The provision object of a toolchain file: a release record's `.toolchain.provision`, or the
    /// provision object itself (a bare `{tool: source}` document). Anything else is refused.
    pub fn toolchain_provision(document: &serde_json::Value) -> Result<BTreeMap<String, String>> {
        let object = document.as_object().ok_or_else(|| {
            failure("[toolchain provision] the file is not a JSON object naming tools to provide")
        })?;
        let provision = match object.get("toolchain") {
            Some(toolchain) => {
                let provision = toolchain
                    .as_object()
                    .and_then(|toolchain| toolchain.get("provision"))
                    .ok_or_else(|| {
                        failure("[toolchain provision] the release record has no .toolchain.provision object")
                    })?;
                provision.as_object().ok_or_else(|| {
                    failure("[toolchain provision] the release record's .toolchain.provision is not an object")
                })?
            }
            None => object,
        };
        let mut entries = BTreeMap::new();
        for (tool, source) in provision {
            let source = source.as_str().ok_or_else(|| {
                failure(format!(
                    "[toolchain provision] {tool}: the source {source} is not a string"
                ))
            })?;
            if entries.insert(tool.clone(), source.to_owned()).is_some() {
                return Err(failure(format!(
                    "[toolchain provision] {tool} is listed twice"
                )));
            }
        }
        Ok(entries)
    }

    /// The outcome of [`prepare`]: ready, or an operational refusal the job reports with exit 1
    /// (a lock that did not come in time, a toolchain that could not be provisioned).
    #[derive(Debug)]
    pub enum Setup {
        Ready(Prepared),
        Refused(String),
    }

    fn get<'a>(environment: &'a Environment, name: &str) -> Option<&'a OsStr> {
        environment
            .get(OsStr::new(name))
            .map(OsString::as_os_str)
            .filter(|value| !value.is_empty())
    }

    fn text(path: &Path) -> Result<String> {
        path.to_str().map(str::to_owned).ok_or_else(|| {
            failure(format!(
                "the runtime path {} is not valid UTF-8",
                path.display()
            ))
        })
    }

    /// `<root>/ccid-cached/<namespace>` and the toolchain root, both absolute.
    pub(crate) fn layout(
        environment: &Environment,
        repository_url: &str,
    ) -> Result<(PathBuf, PathBuf)> {
        let root = get(environment, "CI_CACHE_ROOT")
            .or_else(|| get(environment, "CARGO_HOME"))
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .ok_or_else(|| {
                failure("[runtime] needs an absolute persistent CI_CACHE_ROOT or CARGO_HOME")
            })?;
        let state = root.join("ccid-cached").join(namespace(repository_url));
        let toolchains = match get(environment, "CI_TOOLCHAIN_ROOT") {
            Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
            Some(_) => return Err(failure("CI_TOOLCHAIN_ROOT must be absolute")),
            None => root.join("ccid-cached").join("toolchains"),
        };
        Ok((state, toolchains))
    }

    pub(crate) fn timeout(environment: &Environment) -> Result<Duration> {
        match get(environment, "CI_TIMEOUT") {
            None => Ok(Duration::from_secs(DEFAULT_TIMEOUT_SECONDS)),
            Some(value) => value
                .to_str()
                .and_then(|value| value.parse::<u64>().ok())
                .map(Duration::from_secs)
                .ok_or_else(|| failure("CI_TIMEOUT must be a whole number of seconds")),
        }
    }

    /// The per-repository state lock, shared: any number of runtime jobs hold it together. Only an
    /// exclusive holder (a repository's job script, `flock 9`) makes it wait (`flock -s -w`):
    /// `None` when it did not come in time.
    pub(crate) fn lock_state(state: &Path, timeout: Duration) -> Result<Option<File>> {
        let path = state.join("lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| {
                failure(format!(
                    "[runtime] cannot open the state lock {}: {error}",
                    path.display()
                ))
            })?;
        let deadline = Instant::now() + timeout;
        let mut told = false;
        loop {
            match file.try_lock_shared() {
                Ok(()) => return Ok(Some(file)),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            if !told {
                eprintln!(
                    "ccid runtime: a job of this repository that runs a job script holds {} exclusively; waiting",
                    path.display()
                );
                told = true;
            }
            thread::sleep(POLL.min(deadline - now));
        }
    }

    /// `nix build --no-link --print-out-paths` of the tools at the check-shell's pin: the store
    /// paths in nix's order. With `out_link` the build leaves garbage-collector roots there instead
    /// (`--out-link`, nix numbers them), so the paths outlive the build (a provisioned runtime).
    pub(crate) fn build_tools(
        tools: &[String],
        environment: &Environment,
        out_link: Option<&Path>,
    ) -> Result<Vec<PathBuf>> {
        let source = format!("github:NixOS/nixpkgs/{NIXPKGS_REVISION}?narHash={NIXPKGS_NAR_HASH}");
        let mut command = Command::new("nix");
        command
            .env_clear()
            .envs(environment)
            .arg("build")
            .stdin(Stdio::null());
        match out_link {
            Some(link) => command.arg("--out-link").arg(link),
            None => command.arg("--no-link"),
        };
        command.arg("--print-out-paths");
        for tool in BASE_TOOLS
            .iter()
            .copied()
            .chain(tools.iter().map(String::as_str))
        {
            command.arg(format!("{source}#{tool}"));
        }
        // nix's progress (stderr) streams to the job log as it is written — a hung build must
        // leave its output there — while stdout, the store paths ccid parses, is captured.
        let output = ccidl::tee::run_streamed(
            &mut command,
            ccidl::tee::StreamDest::Capture,
            ccidl::tee::StreamDest::ParentStderr,
        )
        .map_err(|error| failure(format!("[runtime] cannot run nix build: {error}")))?;
        // A reader left behind (a process the build started still holds its output): the exit
        // status decides either way, but the note belongs on the line below.
        let note = if output.detached {
            " (a process the build started still holds its output)"
        } else {
            ""
        };
        if !output.status.success() {
            return Err(failure(format!(
                "[runtime] nix build of the job's tools failed ({}){}{}",
                output.status,
                note,
                if output.stderr_tail.is_empty() {
                    String::new()
                } else {
                    format!("; last output lines:\n{}", output.stderr_tail.joined())
                }
            )));
        }
        if output.detached {
            eprintln!("[runtime] nix build of the job's tools succeeded{note}");
        }
        let paths: Vec<PathBuf> = String::from_utf8(output.stdout)?
            .lines()
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();
        if paths.is_empty() || paths.iter().any(|path| !path.is_absolute()) {
            return Err(failure(
                "[runtime] nix build printed no absolute store paths for the job's tools",
            ));
        }
        Ok(paths)
    }

    /// The tools a runtime builds besides moon and proto: the declared ones, then the FreeBSD cross
    /// compiler when a `[toolchain]` target asks for it.
    fn declared_tools(runtime: &Runtime) -> Vec<String> {
        let mut tools = runtime.config.tools.clone();
        if freebsd(runtime) {
            tools.push(FREEBSD_CC.into());
        }
        tools
    }

    fn freebsd(runtime: &Runtime) -> bool {
        runtime.toolchain.as_ref().is_some_and(|toolchain| {
            toolchain
                .targets
                .iter()
                .any(|target| target.ends_with(FREEBSD_SUFFIX))
        })
    }

    /// Every attribute a runtime builds, in nix's order: moon, proto, then `tools`.
    fn all_tools(tools: &[String]) -> Vec<String> {
        BASE_TOOLS
            .iter()
            .map(|tool| (*tool).to_owned())
            .chain(tools.iter().cloned())
            .collect()
    }

    /// The name a provisioned tool set has below `<dir>/tools`: the pin and the attributes, hashed.
    pub(crate) fn tool_key(tools: &[String]) -> String {
        use sha2::{Digest, Sha256};
        let text = format!(
            "{NIXPKGS_REVISION}\n{NIXPKGS_NAR_HASH}\n{}",
            all_tools(tools).join("\n")
        );
        format!("{:x}", Sha256::digest(text.as_bytes()))[..24].to_owned()
    }

    /// `<dir>/tools/<key>.json`: what `ccid runtime-provision` built for one tool set.
    #[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct ProvisionedTools {
        pub(crate) schema: u32,
        pub(crate) nixpkgs: String,
        pub(crate) tools: Vec<String>,
        pub(crate) paths: Vec<PathBuf>,
    }

    /// The store paths `dir` holds for `tools` (no nix, no daemon: a file read and a look at each path), or the
    /// refusal that names what is missing.
    /// `store` is the nix store directory (`NIX_STORE_DIR`, else `/nix/store`): every recorded path must be one of its
    /// entries. The directory is filled by a more privileged step for an isolated build, so a record naming any other
    /// directory (which would put it on the build's PATH) is refused by name, never trusted.
    pub(crate) fn provisioned_tools(
        dir: &Path,
        tools: &[String],
        store: &Path,
    ) -> std::result::Result<Vec<PathBuf>, String> {
        let wanted = all_tools(tools);
        let file = dir.join("tools").join(format!("{}.json", tool_key(tools)));
        let advice = format!(
            "the prep step runs `ccid runtime-provision --repo . --into {}`",
            dir.display()
        );
        let text = fs::read_to_string(&file).map_err(|error| {
            format!(
                "[runtime] tools {} are not provisioned in {} ({}: {error}); {advice}",
                wanted.join(" "),
                dir.display(),
                file.display()
            )
        })?;
        let record: ProvisionedTools = serde_json::from_str(&text).map_err(|error| {
            format!(
                "[runtime] {} is not a provisioned tool set: {error}",
                file.display()
            )
        })?;
        if record.schema != 1 || record.nixpkgs != NIXPKGS_REVISION || record.tools != wanted {
            return Err(format!(
                "[runtime] {} provisions {} at nixpkgs {}, this runtime needs {} at {NIXPKGS_REVISION}; {advice}",
                file.display(),
                record.tools.join(" "),
                record.nixpkgs,
                wanted.join(" ")
            ));
        }
        if record.paths.is_empty() {
            return Err(format!(
                "[runtime] {} names no store path; {advice}",
                file.display()
            ));
        }
        // An entry of the store itself: its parent is the store, literally (no `..`, no deeper or other directory).
        if let Some(outside) = record.paths.iter().find(|path| {
            path.parent() != Some(store)
                || !matches!(
                    path.components().next_back(),
                    Some(std::path::Component::Normal(_))
                )
        }) {
            return Err(format!(
                "[runtime] the provisioned path {} of {} is not an entry of the nix store {}; {advice}",
                outside.display(),
                file.display(),
                store.display()
            ));
        }
        if let Some(gone) = record
            .paths
            .iter()
            .find(|path| !path.is_absolute() || !path.exists())
        {
            return Err(format!(
                "[runtime] the provisioned store path {} of {} is gone; {advice}",
                gone.display(),
                file.display()
            ));
        }
        Ok(record.paths)
    }

    /// Whether a recorded tool name is a plain name: non-empty, `[A-Za-z0-9._-]+` only, and
    /// neither `"."` nor `".."`. A tool name goes into the garbage-collector root file name
    /// (`roots.join(format!("{tool}-{..}"))`), so anything else (a slash, a parent reference,
    /// whitespace) would name a file outside the roots directory or no plain file at all.
    pub fn plain_tool_name(tool: &str) -> bool {
        !tool.is_empty()
            && tool != "."
            && tool != ".."
            && tool
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    /// Refuse a recorded tool name that is not a plain name, naming the tool, before anything
    /// is created from it.
    fn checked_tool_name(tool: &str) -> Result<()> {
        if plain_tool_name(tool) {
            Ok(())
        } else {
            Err(failure(format!(
                "[toolchain provision] {tool:?} is not a plain tool name (non-empty [A-Za-z0-9._-]+, not \".\" or \"..\")"
            )))
        }
    }

    /// Provide one `--toolchain` entry's nix store path: realise it with `nix-store --realise`
    /// (the way the `[runtime]` tools are realised) and leave a garbage-collector root below
    /// `<into>/toolchain/` so the path outlives the prep step. A path outside the store
    /// directory (`NIX_STORE_DIR`, else `/nix/store`) is refused by name.
    fn realise_tool_path(
        tool: &str,
        path: &Path,
        environment: &Environment,
        into: &Path,
        store: &Path,
    ) -> Result<PathBuf> {
        checked_tool_name(tool)?;
        if path.parent() != Some(store)
            || !matches!(
                path.components().next_back(),
                Some(std::path::Component::Normal(_))
            )
            || !path.is_absolute()
        {
            return Err(failure(format!(
                "[toolchain provision] {tool}: {} is not an entry of the nix store {}",
                path.display(),
                store.display()
            )));
        }
        let roots = into.join("toolchain");
        fs::create_dir_all(&roots)?;
        let root = roots.join(format!(
            "{}-{}",
            tool,
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        let mut command = Command::new("nix-store");
        command
            .env_clear()
            .envs(environment)
            .stdin(Stdio::null())
            .arg("--realise")
            .arg("--add-root")
            .arg(&root)
            .arg(path);
        let output = command.output().map_err(|error| {
            failure(format!(
                "[toolchain provision] {tool}: cannot run nix-store --realise {}: {error}",
                path.display()
            ))
        })?;
        if !output.status.success() {
            return Err(failure(format!(
                "[toolchain provision] {tool}: nix-store --realise {} failed ({}): {}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let realised = String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .map(PathBuf::from)
            .filter(|realised| realised == path);
        if realised.is_none() || !path.exists() {
            return Err(failure(format!(
                "[toolchain provision] {tool}: nix-store --realise did not realise {}",
                path.display()
            )));
        }
        if fs::symlink_metadata(&root).is_err() {
            return Err(failure(format!(
                "[toolchain provision] {tool}: no garbage-collector root was left for {} below {}",
                path.display(),
                roots.display()
            )));
        }
        Ok(path.to_owned())
    }

    /// Provide the exact tools named by `--toolchain`: every entry of the provision object, in
    /// name order. A rustup entry installs that exact toolchain into this environment's Rust
    /// homes under the shared-first toolchain lock (the lock file the `[toolchain]` install
    /// uses); a nix entry is realised with a garbage-collector root below `<into>/toolchain/`.
    /// Everything provided is recorded in `<into>/toolchain.json` (tool -> source, plus for
    /// rustup the toolchain's directory). One rustup toolchain for several tools (cargo and
    /// rustc) is installed once.
    pub(crate) fn provision_toolchain(
        entries: &BTreeMap<String, String>,
        environment: &Environment,
        repository_url: &str,
        into: &Path,
    ) -> Result<PathBuf> {
        // Parse and check every entry before anything is installed or realised.
        let mut parsed: Vec<(String, ToolSource)> = Vec::new();
        for (tool, source) in entries {
            checked_tool_name(tool)?;
            parsed.push((tool.clone(), parse_tool_source(tool, source)?));
        }
        let store = get(environment, "NIX_STORE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(NIX_STORE));
        let mut rustup_names: Vec<String> = Vec::new();
        for (_, source) in &parsed {
            if let ToolSource::Rustup(name) = source {
                if !rustup_names.contains(name) {
                    rustup_names.push(name.clone());
                }
            }
        }
        let mut directories: BTreeMap<String, PathBuf> = BTreeMap::new();
        if !rustup_names.is_empty() {
            let (_, toolchains) = layout(environment, repository_url)?;
            fs::create_dir_all(&toolchains)?;
            let mut probe = environment.clone();
            crate::cache::apply_canonical_rust_homes(&mut probe);
            for name in &rustup_names {
                let directory = toolchain::ensure_exact_toolchain(
                    &toolchains.join("install.lock"),
                    name,
                    timeout(environment)?,
                    &probe,
                )?;
                directories.insert(name.clone(), directory);
            }
        }
        let mut tools = BTreeMap::new();
        for (tool, source) in &parsed {
            match source {
                ToolSource::Rustup(name) => {
                    tools.insert(
                        tool.clone(),
                        ProvidedTool {
                            source: format!("rustup:{name}"),
                            directory: directories.get(name).cloned(),
                        },
                    );
                }
                ToolSource::Nix(path) => {
                    let path = realise_tool_path(tool, path, environment, into, &store)?;
                    tools.insert(
                        tool.clone(),
                        ProvidedTool {
                            source: format!("nix:{}", path.display()),
                            directory: None,
                        },
                    );
                }
            }
        }
        let record = ProvidedToolchain { schema: 1, tools };
        let file = into.join("toolchain.json");
        let partial = into.join(".toolchain.json.partial");
        let mut text = serde_json::to_string_pretty(&record)?;
        text.push('\n');
        fs::write(&partial, text)?;
        fs::rename(&partial, &file)?;
        Ok(file)
    }

    /// What a provisioned runtime does with `<dir>/toolchain.json`, when the file is there: the
    /// nix entries' `bin` directories (checked, below) and, for the rustup entries, the toolchain
    /// name and the provision's Rust homes. `Ok(None)` when there is no such file: nothing changes.
    pub(crate) struct Provided {
        pub(crate) bins: Vec<PathBuf>,
        pub(crate) toolchain: Option<String>,
        pub(crate) directory: Option<PathBuf>,
    }

    pub(crate) fn provisioned_toolchain(
        dir: &Path,
        store: &Path,
    ) -> std::result::Result<Option<Provided>, String> {
        let file = dir.join("toolchain.json");
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("[runtime] cannot read {}: {error}", file.display())),
        };
        let record: ProvidedToolchain = serde_json::from_str(&text).map_err(|error| {
            format!(
                "[runtime] {} is not a provisioned toolchain: {error}",
                file.display()
            )
        })?;
        if record.schema != 1 {
            return Err(format!(
                "[runtime] {} has schema {}, this runtime reads schema 1",
                file.display(),
                record.schema
            ));
        }
        let mut bins: Vec<PathBuf> = Vec::new();
        let mut toolchain_name: Option<String> = None;
        let mut rustup_directory: Option<PathBuf> = None;
        for (tool, provided) in &record.tools {
            let parsed =
                parse_tool_source(tool, &provided.source).map_err(|error| error.to_string())?;
            match parsed {
                ToolSource::Nix(path) => {
                    if path.parent() != Some(store)
                        || !matches!(
                            path.components().next_back(),
                            Some(std::path::Component::Normal(_))
                        )
                        || !path.is_absolute()
                    {
                        return Err(format!(
                            "[runtime] the provisioned tool {tool} ({}) is not an entry of the nix store {}",
                            path.display(),
                            store.display()
                        ));
                    }
                    if !path.exists() {
                        return Err(format!(
                            "[runtime] the provisioned tool {tool} store path {} is gone",
                            path.display()
                        ));
                    }
                    bins.push(path.join("bin"));
                }
                ToolSource::Rustup(name) => {
                    match &toolchain_name {
                        None => toolchain_name = Some(name.clone()),
                        Some(existing) if *existing == name => {}
                        Some(existing) => {
                            return Err(format!(
                                "[runtime] {} provisions two rustup toolchains ({existing} for another tool, {name} for {tool}); a provisioned runtime sets one RUSTUP_TOOLCHAIN",
                                file.display()
                            ));
                        }
                    }
                    if let Some(directory) = &provided.directory {
                        if !directory.is_dir() {
                            return Err(format!(
                                "[runtime] the provisioned rustup toolchain {name} for {tool} is not installed: its directory {} is not there",
                                directory.display()
                            ));
                        }
                        if rustup_directory.is_none() {
                            rustup_directory = Some(directory.clone());
                        }
                    }
                }
            }
        }
        Ok(Some(Provided {
            bins,
            toolchain: toolchain_name,
            directory: rustup_directory,
        }))
    }

    /// `ccid runtime-provision`: build `runtime`'s tools at the check-shell's pin with garbage-collector roots
    /// below `<into>/tools/<key>/`, record the store paths in `<into>/tools/<key>.json` for a later runtime with
    /// `CCID_RUNTIME_PROVISIONED=<into>`, and install a declared `[toolchain]` into this environment's Rust homes
    /// under the shared-first toolchain lock. With `toolchain` (the `--toolchain` provision object) every entry
    /// is also provided and recorded in `<into>/toolchain.json`. Returns the record's path. This step may use
    /// nix and the network; the provisioned runtime never does.
    pub fn provision(
        runtime: &Runtime,
        environment: &Environment,
        repository_url: &str,
        into: &Path,
    ) -> Result<PathBuf> {
        provision_with_toolchain(runtime, environment, repository_url, into, None)
    }

    /// [`provision`] with the `--toolchain` entries given (`None`: as before, no `toolchain.json`).
    pub fn provision_with_toolchain(
        runtime: &Runtime,
        environment: &Environment,
        repository_url: &str,
        into: &Path,
        toolchain: Option<&BTreeMap<String, String>>,
    ) -> Result<PathBuf> {
        let tools = declared_tools(runtime);
        let key = tool_key(&tools);
        let roots = into.join("tools").join(&key);
        fs::create_dir_all(&roots)?;
        let paths = build_tools(&tools, environment, Some(&roots.join("root")))?;
        let record = ProvisionedTools {
            schema: 1,
            nixpkgs: NIXPKGS_REVISION.into(),
            tools: all_tools(&tools),
            paths,
        };
        let file = into.join("tools").join(format!("{key}.json"));
        let partial = into.join("tools").join(format!(".{key}.json.partial"));
        let mut text = serde_json::to_string_pretty(&record)?;
        text.push('\n');
        fs::write(&partial, text)?;
        fs::rename(&partial, &file)?;
        if let Some(declared) = &runtime.toolchain {
            let (_, toolchains) = layout(environment, repository_url)?;
            fs::create_dir_all(&toolchains)?;
            let mut probe = environment.clone();
            crate::cache::apply_canonical_rust_homes(&mut probe);
            let held = toolchain::ensure(
                &toolchains.join("install.lock"),
                &want_of(declared)?,
                timeout(environment)?,
                &probe,
            )?;
            drop(held);
        }
        if let Some(entries) = toolchain {
            provision_toolchain(entries, environment, repository_url, into)?;
        }
        Ok(file)
    }

    fn want_of(declared: &super::ToolchainConfig) -> Result<toolchain::Want> {
        Ok(toolchain::Want {
            nightly: declared.nightly,
            targets: declared
                .targets
                .iter()
                .map(|target| toolchain::parse_target(target))
                .collect::<Result<_>>()?,
        })
    }

    /// `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n` for every pair, after the `GIT_CONFIG_COUNT`
    /// entries the environment already carries, and the new count.
    pub(crate) fn git_config(
        environment: &Environment,
        pairs: &[(String, String)],
    ) -> Result<BTreeMap<String, String>> {
        let base = match get(environment, "GIT_CONFIG_COUNT") {
            None => 0,
            Some(count) => count
                .to_str()
                .and_then(|count| count.parse::<usize>().ok())
                .ok_or_else(|| failure("GIT_CONFIG_COUNT must be a whole number"))?,
        };
        let mut variables = BTreeMap::new();
        for (offset, (key, value)) in pairs.iter().enumerate() {
            variables.insert(format!("GIT_CONFIG_KEY_{}", base + offset), key.clone());
            variables.insert(format!("GIT_CONFIG_VALUE_{}", base + offset), value.clone());
        }
        variables.insert("GIT_CONFIG_COUNT".into(), (base + pairs.len()).to_string());
        Ok(variables)
    }

    /// The sha256 of `git archive --format=tar HEAD` (the script's `SOURCE_SHA256`), when the job
    /// runs in a git checkout; `None` for a plain source export.
    fn source_sha256(git: &OsStr, environment: &Environment) -> Result<Option<String>> {
        use sha2::{Digest, Sha256};
        if !Path::new(".git").exists() {
            return Ok(None);
        }
        let mut child = Command::new(git)
            .env_clear()
            .envs(environment)
            .args(["archive", "--format=tar", "HEAD"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| failure(format!("git archive: {error}")))?;
        let mut hasher = Sha256::new();
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure("git archive: no output"))?;
        let mut buffer = vec![0u8; 1 << 16];
        loop {
            let read = match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            hasher.update(&buffer[..read]);
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(failure(format!("git archive HEAD failed ({status})")));
        }
        Ok(Some(format!("{:x}", hasher.finalize())))
    }

    fn prepend(path: &Path, rest: &OsStr) -> Result<String> {
        let mut entries = vec![path.to_owned()];
        entries.extend(std::env::split_paths(rest));
        text(Path::new(&std::env::join_paths(entries)?))
    }

    /// Set the runtime up for a job of `repository_url` whose process environment (with the
    /// job's own variables applied) is `environment`. Creates the state directories, takes the
    /// state lock, builds the tools and, with `[toolchain]`, takes the shared toolchain lock.
    pub fn prepare(
        runtime: &Runtime,
        environment: &Environment,
        repository_url: &str,
        exe: &Path,
        git: &OsStr,
        fleet_pairs: &[(String, String)],
    ) -> Result<Setup> {
        let (state, toolchains) = layout(environment, repository_url)?;
        for dir in [&state, &toolchains] {
            fs::create_dir_all(dir).map_err(|error| {
                failure(format!(
                    "[runtime] cannot create {}: {error}",
                    dir.display()
                ))
            })?;
        }
        let timeout = timeout(environment)?;
        let Some(state_lock) = lock_state(&state, timeout)? else {
            return Ok(Setup::Refused(format!(
                "timed out after {} s waiting for the job state lock {}",
                timeout.as_secs(),
                state.join("lock").display()
            )));
        };
        let moon_home = state.join("moon-home");
        fs::create_dir_all(&moon_home)?;
        // The FreeBSD cross target is an opt-in capability: declaring `stable:x86_64-unknown-freebsd` in
        // `[toolchain] targets` (rustup brings the standard library) adds the nixpkgs cross compiler
        // with its FreeBSD sysroot and points cargo and the `cc` crate at it. No network, content-keyed.
        let freebsd = freebsd(runtime);
        let tools = declared_tools(runtime);
        // A provisioned runtime (CCID_RUNTIME_PROVISIONED) runs no nix and installs nothing.
        let provisioned = get(environment, PROVISIONED_ENV).map(PathBuf::from);
        let store_dir =
            Path::new(get(environment, "NIX_STORE_DIR").unwrap_or(OsStr::new(NIX_STORE)))
                .to_owned();
        let tool_paths = match &provisioned {
            Some(dir) => match provisioned_tools(dir, &tools, &store_dir) {
                Ok(paths) => paths,
                Err(message) => return Ok(Setup::Refused(message)),
            },
            None => build_tools(&tools, environment, None)?,
        };
        // A provisioned exact toolchain, when the prep step recorded one: its nix entries' bins
        // go in front of the [runtime] tools on PATH, and its rustup entry selects the toolchain
        // and the provision's Rust homes. Nothing is installed; a recorded store path that is
        // gone, or a toolchain whose directory is gone, refuses by name here (exit 1).
        let provided = match &provisioned {
            Some(dir) => match provisioned_toolchain(dir, &store_dir) {
                Ok(provided) => provided,
                Err(message) => return Ok(Setup::Refused(message)),
            },
            None => None,
        };
        let proto_home = toolchains.join("proto");
        let mut variables: BTreeMap<String, String> = BTreeMap::new();
        // PATH as the script built it: each tool's bin in front (the last one first), then the
        // directory of this ccid and proto's shims and bin.
        let mut path: OsString = get(environment, "PATH").unwrap_or_default().to_owned();
        for tool in &tool_paths {
            path = prepend(&tool.join("bin"), &path)?.into();
        }
        for entry in [proto_home.join("bin"), proto_home.join("shims")] {
            path = prepend(&entry, &path)?.into();
        }
        let exe_dir = exe
            .parent()
            .ok_or_else(|| failure("the ccid executable has no directory"))?;
        path = prepend(exe_dir, &path)?.into();
        if freebsd {
            let bin = tool_paths
                .last()
                .map(|tool| tool.join("bin"))
                .unwrap_or_default();
            let cc = text(&bin.join("x86_64-unknown-freebsd-cc"))?;
            // The store path names the compiler and its sysroot: a check lists CC_x86_64_unknown_freebsd
            // in `cache_env` (a check sees only declared variables) so a different sysroot is a different verdict.
            variables.insert(
                "CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_LINKER".into(),
                cc.clone(),
            );
            variables.insert(
                "AR_x86_64_unknown_freebsd".into(),
                text(&bin.join("x86_64-unknown-freebsd-ar"))?,
            );
            variables.insert("CC_x86_64_unknown_freebsd".into(), cc);
        }
        variables.insert("PROTO_HOME".into(), text(&proto_home)?);
        variables.insert("MOON_HOME".into(), text(&moon_home)?);
        for (name, value) in [
            ("PROTO_AUTO_CLEAN", "false"),
            ("PROTO_TELEMETRY", "false"),
            ("PROTO_YES", "true"),
        ] {
            variables.insert(name.into(), value.into());
        }
        if runtime.toolchain.is_some() {
            let jobs = get(environment, "CI_JOBS")
                .map(|jobs| jobs.to_string_lossy().into_owned())
                .unwrap_or_else(|| "2".into());
            let test_threads = get(environment, "CI_TEST_THREADS")
                .map(|threads| threads.to_string_lossy().into_owned())
                .unwrap_or_else(|| "2".into());
            for (name, value) in [
                ("RUSTUP_INIT_SKIP_PATH_CHECK", "yes".to_owned()),
                // A provisioned exact toolchain (recorded by the prep step) wins over stable:
                // it is the toolchain the release was built with.
                (
                    "RUSTUP_TOOLCHAIN",
                    provided
                        .as_ref()
                        .and_then(|provided| provided.toolchain.clone())
                        .unwrap_or_else(|| "stable".to_owned()),
                ),
                ("CI_JOBS", jobs.clone()),
                ("CARGO_BUILD_JOBS", jobs),
                ("RUST_TEST_THREADS", test_threads),
                ("CARGO_NET_GIT_FETCH_WITH_CLI", "true".to_owned()),
            ] {
                variables.insert(name.into(), value);
            }
        }
        // The provisioned exact toolchain, when one was recorded: it overrides the declared
        // [toolchain]'s stable above (RUSTUP_TOOLCHAIN), puts its nix bins in front of the
        // [runtime] tools (before them, after ccid and proto as below), and names the Rust
        // homes the toolchain was installed into. The [toolchain] lock below still runs in
        // provisioned mode, which installs nothing and refuses a missing piece by name.
        if let Some(provided) = &provided {
            let toolchain_name = &provided.toolchain;
            if let Some(name) = toolchain_name {
                variables.insert("RUSTUP_TOOLCHAIN".into(), name.clone());
            }
            if let Some(directory) = &provided.directory {
                // The provision's Rust homes: the caller names them the way `ccid check` does
                // (the canonical `CCID_RUSTUP_HOME`/`CCID_CARGO_HOME`, else `RUSTUP_HOME`/
                // `CARGO_HOME`), and the recorded directory must sit in the rustup home they
                // name — a `[toolchain]` lock below probes that home, so a directory planted
                // beside a different home cannot select it. Set both homes for the command.
                let canonical = |name: &str| {
                    get(environment, name)
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                };
                let rustup_home = canonical("CCID_RUSTUP_HOME")
                    .or_else(|| canonical("RUSTUP_HOME"))
                    .unwrap_or_else(|| {
                        directory
                            .parent()
                            .and_then(|p| p.parent())
                            .map(Path::to_owned)
                            .unwrap_or_default()
                    });
                if !rustup_home.as_os_str().is_empty()
                    && directory.parent().and_then(|p| p.parent()) != Some(&rustup_home)
                {
                    return Ok(Setup::Refused(format!(
                        "[runtime] the provisioned rustup toolchain directory {} is not under the rustup home {} this runtime was given",
                        directory.display(),
                        rustup_home.display()
                    )));
                }
                if !rustup_home.as_os_str().is_empty() {
                    variables.insert("RUSTUP_HOME".into(), text(&rustup_home)?);
                }
                if let Some(cargo_home) =
                    canonical("CCID_CARGO_HOME").or_else(|| canonical("CARGO_HOME"))
                {
                    variables.insert("CARGO_HOME".into(), text(&cargo_home)?);
                }
            }
            // The exact tools' directories go on PATH last (below, just before PATH is
            // stored): the rustup toolchain's bin, then the nix entries' bins in front of
            // it and of every [runtime] tool.
        }
        variables.extend(git_config(environment, fleet_pairs)?);
        let mut toolchain_lock = None;
        if let Some(declared) = &runtime.toolchain {
            // The job's environment so far, with the Rust homes `ccid check` will use.
            let mut probe = environment.clone();
            for (name, value) in &variables {
                probe.insert(name.into(), value.into());
            }
            probe.insert("PATH".into(), path.clone());
            crate::cache::apply_canonical_rust_homes(&mut probe);
            let want = want_of(declared)?;
            let lock = toolchains.join("install.lock");
            let held = if provisioned.is_some() {
                toolchain::ensure_provisioned(&lock, &want, timeout, &probe)
            } else {
                toolchain::ensure(&lock, &want, timeout, &probe)
            };
            match held {
                Ok(held) => toolchain_lock = Some(held),
                Err(error) => return Ok(Setup::Refused(error.to_string())),
            }
            if runtime.config.install_root {
                let root = state.join("install-bin");
                fs::create_dir_all(root.join("bin"))?;
                variables.insert("CARGO_INSTALL_ROOT".into(), text(&root)?);
                path = prepend(&root.join("bin"), &path)?.into();
                probe.insert("PATH".into(), path.clone());
            }
            let cargo = match toolchain::stable_cargo(&probe) {
                Ok(cargo) => cargo,
                Err(error) => return Ok(Setup::Refused(error.to_string())),
            };
            let directory = cargo
                .parent()
                .ok_or_else(|| failure("the stable cargo has no directory"))?;
            path = prepend(directory, &path)?.into();
        } else if runtime.config.install_root {
            let root = state.join("install-bin");
            fs::create_dir_all(root.join("bin"))?;
            variables.insert("CARGO_INSTALL_ROOT".into(), text(&root)?);
            path = prepend(&root.join("bin"), &path)?.into();
        }
        let artifacts = match get(environment, "ARTIFACT_ROOT") {
            Some(root) if Path::new(root).is_absolute() => PathBuf::from(root),
            Some(_) => return Err(failure("ARTIFACT_ROOT must be absolute")),
            None => state.join("release-artifacts"),
        };
        fs::create_dir_all(&artifacts)?;
        variables.insert("ARTIFACT_ROOT".into(), text(&artifacts)?);
        for (name, directory) in &runtime.config.state_env {
            let directory = state.join(directory);
            fs::create_dir_all(&directory)?;
            variables.insert(name.clone(), text(&directory)?);
        }
        if let Some(digest) = source_sha256(git, environment)? {
            variables.insert("SOURCE_SHA256".into(), digest);
        }
        if let Some(provided) = &provided {
            if let Some(directory) = &provided.directory {
                path = prepend(&directory.join("bin"), &path)?.into();
            }
            for bin in provided.bins.iter().rev() {
                path = prepend(bin, &path)?.into();
            }
        }
        variables.insert(
            "PATH".into(),
            path.into_string()
                .map_err(|_| failure("PATH is not valid UTF-8"))?,
        );
        eprintln!(
            "ccid runtime: state {} (tools: {})",
            state.display(),
            BASE_TOOLS
                .iter()
                .copied()
                .chain(tools.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        );
        Ok(Setup::Ready(Prepared {
            environment: variables,
            state_lock,
            toolchain_lock,
        }))
    }
}

#[cfg(test)]
mod tests;
