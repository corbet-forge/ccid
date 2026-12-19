//! The committed-lock helpers that the verdict key and the floating resolution both read (moved out of
//! `cached_verdict`, so that `float` needs nothing above its own crate).
use ccidl::{failure, is_hex, Result};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Generated directories that are not part of the committed tree. Git's own path list already
/// excludes them; an archive export (no `.git`) is walked with the same exclusion.
pub const GENERATED: &[&str] = &[".git", ".moon", ".ccid", "target", "node_modules"];

pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|error| failure(format!("Verdict key needs git: {error}")))?;
    if !output.status.success() {
        return Err(failure(format!(
            "Verdict key git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub fn is_repository(root: &Path) -> bool {
    root.join(".git").exists()
}

/// Directories whose committed locks never decide a build (fuzz harnesses, vendored trees,
/// installed packages). The same exclusion the land's nested-lock scan uses.
const LOCK_SKIP: &[&str] = &["fuzz", "target", "node_modules", "vendor"];

pub fn lock_paths(root: &Path, commit: &str) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    if is_repository(root) {
        let listing = git(root, &["ls-tree", "-r", "--name-only", commit])?;
        for path in listing.lines() {
            if path.rsplit('/').next() == Some("Cargo.lock")
                && !path
                    .split('/')
                    .any(|component| LOCK_SKIP.contains(&component))
            {
                paths.push(path.to_owned());
            }
        }
    } else {
        paths = walked_lock_paths(root)?;
    }
    Ok(paths)
}

/// The locks of an exported tree (no repository to ask), with the same exclusions.
pub fn walked_lock_paths(root: &Path) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    {
        fn walk(root: &Path, path: &Path, out: &mut Vec<String>) -> Result<()> {
            let mut entries: Vec<PathBuf> = fs::read_dir(path)?
                .collect::<std::io::Result<Vec<_>>>()?
                .into_iter()
                .map(|entry| entry.path())
                .collect();
            entries.sort();
            for entry in entries {
                let name = entry.file_name().and_then(OsStr::to_str).unwrap_or("");
                if (GENERATED.contains(&name) || LOCK_SKIP.contains(&name)) && entry.is_dir() {
                    continue;
                }
                if entry.is_dir() {
                    walk(root, &entry, out)?;
                } else if name == "Cargo.lock" {
                    let relative = entry
                        .strip_prefix(root)?
                        .to_str()
                        .ok_or_else(|| failure("Verdict key paths require UTF-8"))?
                        .replace('\\', "/");
                    out.push(relative);
                }
            }
            Ok(())
        }
        walk(root, root, &mut paths)?;
    }
    Ok(paths)
}

/// The git dependency commits of the given locks (`(lock path, lock text)`), keyed
/// `<lock path>:<package>:<url>`.
pub fn lock_dependencies<'a>(
    locks: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<BTreeMap<String, String>> {
    let mut resolved = BTreeMap::new();
    for (path, text) in locks {
        let value: toml::Value = toml::from_str(text)
            .map_err(|error| failure(format!("Committed lock {path} is not TOML: {error}")))?;
        for package in value
            .get("package")
            .and_then(|packages| packages.as_array())
            .into_iter()
            .flatten()
        {
            let (Some(name), Some(source)) = (
                package.get("name").and_then(|name| name.as_str()),
                package.get("source").and_then(|source| source.as_str()),
            ) else {
                continue;
            };
            let Some(rest) = source.strip_prefix("git+") else {
                continue;
            };
            let Some((url, rev)) = rest.split_once('#') else {
                return Err(failure(format!(
                    "Committed lock {path} pins {name} from git without a commit"
                )));
            };
            let url = url.split('?').next().unwrap_or(url);
            if !is_hex(rev, 40) {
                return Err(failure(format!(
                    "Committed lock {path} pins {name} at a non-commit revision"
                )));
            }
            resolved.insert(format!("{path}:{name}:{url}"), rev.to_owned());
        }
    }
    Ok(resolved)
}

/// Cargo's package-id specification for one git package: the lock's source without its
/// `#<commit>` fragment, keeping the `git+` scheme and the `?branch=` query.
pub fn git_spec(url: &str, name: &str, version: &str) -> String {
    format!("git+{url}#{name}@{version}")
}
