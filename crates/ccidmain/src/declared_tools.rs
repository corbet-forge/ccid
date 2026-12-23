//! `[[tools]]`: released programs a job needs, each one file named by version, address and sha256 (docs/job-runtime.md).
//! `job-run` fetches them, verifies the digest and puts them on the job's `PATH`. Nothing is built and no token is sent.

use crate::{failure, Result};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// The file name on `PATH`.
    pub name: String,
    pub version: String,
    /// An `https://` address of the program itself (not an archive).
    pub url: String,
    /// Lower-case hex sha256 of that file.
    pub sha256: String,
}

/// Refuse a list that could not be fetched as written.
pub(crate) fn validate(tools: &[Tool]) -> Result<()> {
    let plain = |text: &str| {
        !text.is_empty()
            && !text.starts_with(['.', '-'])
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
    };
    let mut names = BTreeSet::new();
    for tool in tools {
        let refuse = |why: &str| Err(failure(format!("[[tools]] {:?}: {why}", tool.name)));
        if !plain(&tool.name) {
            return refuse("name must be a plain file name");
        }
        if !names.insert(&tool.name) {
            return refuse("declared twice");
        }
        if !plain(&tool.version) {
            return refuse("version must be a plain word such as 1.2.3");
        }
        let host = tool.url.strip_prefix("https://").unwrap_or_default();
        let host = host.split('/').next().unwrap_or_default();
        if host.is_empty()
            || host.contains('@')
            || tool
                .url
                .contains(|c: char| c.is_whitespace() || c.is_control())
        {
            return refuse("url must be an https:// address without credentials");
        }
        if tool.sha256.len() != 64
            || !tool
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return refuse("sha256 must be 64 lower-case hex digits");
        }
    }
    Ok(())
}

/// Where fetched tools are kept between jobs: under the runner's tool root where a job may write there (a runner's own is
/// often read-only to its jobs), else the user's cache. Entries are named by their digest, so two jobs never want
/// different bytes under one name.
fn store() -> PathBuf {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    [
        set("CCID_TOOL_ROOT").map(PathBuf::from),
        set("XDG_CACHE_HOME").map(PathBuf::from),
        set("HOME").map(|home| PathBuf::from(home).join(".cache")),
    ]
    .into_iter()
    .flatten()
    .map(|root| root.join("ccid-declared-tools"))
    .find(|store| fs::create_dir_all(store).is_ok() && tempfile::tempfile_in(store).is_ok())
    .unwrap_or_else(|| std::env::temp_dir().join("ccid-declared-tools"))
}

fn digest(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some(
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// The verified program of `tool` in `store`, fetched when it is not there or no longer matches.
fn kept(tool: &Tool, store: &Path) -> Result<PathBuf> {
    let directory = store.join(&tool.sha256);
    let file = directory.join(&tool.name);
    if digest(&file).as_deref() == Some(&tool.sha256) {
        return Ok(file);
    }
    let unwritable = |error: std::io::Error| {
        failure(format!(
            "cannot keep tool {} in {}: {error}",
            tool.name,
            directory.display()
        ))
    };
    fs::create_dir_all(&directory).map_err(unwritable)?;
    let part = tempfile::NamedTempFile::new_in(&directory).map_err(unwritable)?;
    let status = Command::new("curl")
        .args(["-q", "--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args([
            "--connect-timeout",
            "30",
            "--max-time",
            "300",
            "--retry",
            "3",
        ])
        .arg("--output")
        .arg(part.path())
        .arg("--")
        .arg(&tool.url)
        .status()
        .map_err(|error| failure(format!("cannot run curl for tool {}: {error}", tool.name)))?;
    if !status.success() {
        return Err(failure(format!(
            "tool {} {} could not be fetched from {} ({status})",
            tool.name, tool.version, tool.url
        )));
    }
    let found = digest(part.path()).unwrap_or_default();
    if found != tool.sha256 {
        return Err(failure(format!(
            "tool {} {} from {} has sha256 {found}, not the declared {}: it is not run",
            tool.name, tool.version, tool.url, tool.sha256
        )));
    }
    part.persist(&file)
        .map_err(|error| failure(format!("cannot keep tool {}: {error}", tool.name)))?;
    Ok(file)
}

/// The tools of one job, in a directory of its own that lives as long as this value.
pub(crate) struct Provided {
    directory: tempfile::TempDir,
}

impl Provided {
    /// `path` with the tools' directory in front.
    pub(crate) fn path(&self, path: &OsStr) -> Result<OsString> {
        std::env::join_paths(
            std::iter::once(self.directory.path().to_owned()).chain(std::env::split_paths(path)),
        )
        .map_err(|error| failure(format!("cannot put the tools on PATH: {error}")))
    }
}

/// Fetch every declared tool. The job gets copies: nothing another job writes into the shared store lands on its `PATH`,
/// and each copy is checked again after it is made.
pub(crate) fn provide(tools: &[Tool]) -> Result<Option<Provided>> {
    if tools.is_empty() {
        return Ok(None);
    }
    let store = store();
    let directory = tempfile::Builder::new().prefix("ccid-tools-").tempdir()?;
    for tool in tools {
        let source = kept(tool, &store)?;
        let copy = directory.path().join(&tool.name);
        fs::copy(&source, &copy)?;
        if digest(&copy).as_deref() != Some(&tool.sha256) {
            return Err(failure(format!(
                "tool {} changed while it was copied: it is not run",
                tool.name
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&copy, fs::Permissions::from_mode(0o555))?;
        }
        eprintln!("ccid job-run: tool {} {}", tool.name, tool.version);
    }
    Ok(Some(Provided { directory }))
}
