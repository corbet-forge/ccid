//! `kind = "pack"`: the registry packages of a library, made once (operating model R8, R23, R24, U6, A8).
//!
//! ```toml
//! [checks.pack]
//! kind = "pack"
//! crates = "."                        # the directory of the published crate's Cargo.toml
//! npm = "js/@corbet-labs/cgreet"      # the directory of its package.json
//! jsr = "js/@corbet-labs/cgreet"      # the directory of its jsr.json / deno.json(c)
//! pypi = "py"                         # the directory of its pyproject.toml
//!
//! [release]
//! kind = "library"
//! version = "Cargo.toml"
//! registries = ["crates", "npm", "jsr", "pypi"]
//! build = ["pack"]
//! ```
//!
//! A pack is the first build check of a release run, so a library that cannot pack fails before anything is public
//! (R23). It is never a check of a job (a commit's verify does not pack: A8), and it is never cached: the release
//! run makes its files from the commit. It leaves exactly these files in `$CIDR_RELEASE_DIR`, which become the assets
//! of the release, the files of every copy and the files the registries receive:
//!
//! | key | file |
//! |---|---|
//! | `crates` | `<name>-<version>.crate` (`cargo package --locked`, from the clean checkout) |
//! | `npm` | `<name>-<version>.tgz`, a scoped `@scope/name` as `scope-name-<version>.tgz` (`npm pack`, so `prepack` builds) |
//! | `jsr` | `scope-name-<version>.jsr.tar.gz` (the tarball `deno publish` uploads, made here; see below) |
//! | `pypi` | `<norm>-<version>.tar.gz` and `<norm>-<version>-py3-none-any.whl` (`uv build`) |
//!
//! The package versions must equal the release version. The Python build backend is pinned by hashes in
//! `<pypi>/build-constraints.txt`, a lock file refreshed with the other locks. `SOURCE_DATE_EPOCH` is the committer
//! time of the commit, so a repeated pack of the same commit is byte-identical. A pack runs with the release
//! build's environment (no credentials); the only network use is the fetch of what a lock names.
use crate::{failure, release, release::version, set, value, Check, Result, Runner};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The `kind` of a pack check.
pub(crate) const KIND: &str = "pack";
/// The hash-locked build requirements of a Python package, beside its `pyproject.toml`.
pub(crate) const BUILD_CONSTRAINTS: &str = "build-constraints.txt";

/// The directory keys of a pack check, in packing order.
fn keys(check: &Check) -> [(&'static str, Option<&str>); 4] {
    [
        ("crates", check.crates.as_deref()),
        ("npm", check.npm.as_deref()),
        ("jsr", check.jsr.as_deref()),
        ("pypi", check.pypi.as_deref()),
    ]
}

/// The registries a pack check packs for.
pub(crate) fn registries(check: &Check) -> Vec<release::Registry> {
    keys(check)
        .into_iter()
        .filter(|(_, dir)| dir.is_some())
        .map(|(key, _)| match key {
            "crates" => release::Registry::Crates,
            "npm" => release::Registry::Npm,
            "jsr" => release::Registry::Jsr,
            _ => release::Registry::Pypi,
        })
        .collect()
}

/// A directory of the repository: `.` or a plain relative path.
fn check_directory(key: &str, dir: &str) -> Result<()> {
    if dir == "." {
        return Ok(());
    }
    version::check_relative(dir).map_err(|_| {
        failure(format!(
            "pack {key} = {dir:?} must be a directory inside the repository (no .., no absolute path)"
        ))
    })
}

/// The static rules of a pack check (refused when the manifest is read).
pub(crate) fn validate(check: &Check) -> Result<()> {
    if keys(check).iter().all(|(_, dir)| dir.is_none()) {
        return Err(failure(
            "kind = \"pack\" names the package directories it packs: at least one of crates, npm, jsr and pypi",
        ));
    }
    for (key, dir) in keys(check) {
        if let Some(dir) = dir {
            check_directory(key, dir)?;
        }
    }
    // The outputs are not tree files and the result is never reused: no other key means anything here.
    let bare = Check {
        kind: KIND.into(),
        crates: check.crates.clone(),
        npm: check.npm.clone(),
        jsr: check.jsr.clone(),
        pypi: check.pypi.clone(),
        ..Check::default()
    };
    if serde_json::to_value(check)? != serde_json::to_value(&bare)? {
        return Err(failure(
            "kind = \"pack\" takes crates, npm, jsr and pypi only: no commands, cache_* or other keys (a pack is never cached)",
        ));
    }
    Ok(())
}

/// One package a pack makes, with the facts its files are named by.
#[derive(Debug, PartialEq, Eq)]
struct Package {
    registry: &'static str,
    /// The directory, relative to the repository.
    dir: String,
    name: String,
    /// Where the version was read, for messages.
    file: String,
    version: String,
}

fn join(dir: &str, file: &str) -> String {
    if dir == "." {
        file.to_owned()
    } else {
        format!("{dir}/{file}")
    }
}

fn read_text(root: &Path, file: &str) -> Result<String> {
    fs::read_to_string(root.join(file))
        .map_err(|error| failure(format!("pack cannot read {file}: {error}")))
}

fn string_at<'a>(value: &'a toml::Value, path: &[&str]) -> Option<&'a str> {
    let mut at = value;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str()
}

/// The JSR package config files in discovery order: `deno.json` and `deno.jsonc` before the additional
/// `jsr.json`/`jsr.jsonc`, as the publish tooling resolves them.
const JSR_CONFIG_NAMES: [&str; 4] = ["deno.json", "deno.jsonc", "jsr.json", "jsr.jsonc"];

/// Read the package config of a JSR package directory: which file deno publish resolves, and its JSON
/// (comments and trailing commas stripped, so `deno.jsonc`/`jsr.jsonc` read as deno reads them).
fn jsr_config(root: &Path, dir: &str) -> Result<(String, serde_json::Value)> {
    for name in JSR_CONFIG_NAMES {
        let file = join(dir, name);
        let path = root.join(&file);
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)
            .map_err(|error| failure(format!("pack cannot read {file}: {error}")))?;
        let stripped = strip_json_comments(&text);
        let json: serde_json::Value = serde_json::from_str(&stripped)
            .map_err(|error| failure(format!("{file} is not JSON: {error}")))?;
        return Ok((file, json));
    }
    Err(failure(format!(
        "pack jsr: {} holds no package config (deno.json, deno.jsonc, jsr.json or jsr.jsonc)",
        if dir == "." { "." } else { dir }
    )))
}

/// Strip `//` and `/* */` comments and trailing commas from JSON text, outside strings: the JSONC a
/// `deno.jsonc`/`jsr.jsonc` may hold.
pub(crate) fn strip_jsonc(text: &str) -> String {
    strip_json_comments(text)
}

fn strip_json_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                out.push(b'"');
                i += 1;
                while i < bytes.len() {
                    out.push(bytes[i]);
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                        out.push(bytes[i]);
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    // Trailing commas: a comma whose next non-whitespace byte closes an object or array.
    let mut done: Vec<u8> = Vec::with_capacity(out.len());
    let mut j = 0;
    while j < out.len() {
        if out[j] == b',' {
            let mut k = j + 1;
            while k < out.len() && out[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < out.len() && (out[k] == b'}' || out[k] == b']') {
                j += 1;
                continue;
            }
        }
        done.push(out[j]);
        j += 1;
    }
    String::from_utf8_lossy(&done).into_owned()
}

/// Name and version of each package from its own manifest file. A version that is not a literal string
/// (`version.workspace = true`, `dynamic = ["version"]`) is refused: the release version must be readable.
fn packages(root: &Path, check: &Check) -> Result<Vec<Package>> {
    let mut found = Vec::new();
    for (key, dir) in keys(check) {
        let Some(dir) = dir else { continue };
        if key == "jsr" {
            let (file, json) = jsr_config(root, dir)?;
            let field = |name: &str| json.get(name).and_then(|v| v.as_str()).map(str::to_owned);
            let (Some(name), Some(found_version)) = (field("name"), field("version")) else {
                return Err(failure(format!(
                    "{file} holds no literal name and version (a workspace-inherited or dynamic version cannot be released)"
                )));
            };
            if !valid_jsr_name(&name) {
                return Err(failure(format!(
                    "{file} names {name:?}: a JSR package name must be @scope/name"
                )));
            }
            found.push(Package {
                registry: "jsr",
                dir: dir.to_owned(),
                name,
                file,
                version: found_version,
            });
            continue;
        }
        let (registry, file) = match key {
            "crates" => ("crates", join(dir, "Cargo.toml")),
            "npm" => ("npm", join(dir, "package.json")),
            _ => ("pypi", join(dir, "pyproject.toml")),
        };
        let text = read_text(root, &file)?;
        let (name, found_version) = match registry {
            "npm" => {
                let json: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|error| failure(format!("{file} is not JSON: {error}")))?;
                let field = |name: &str| json.get(name).and_then(|v| v.as_str()).map(str::to_owned);
                (field("name"), field("version"))
            }
            _ => {
                let table: toml::Value = toml::from_str(&text)
                    .map_err(|error| failure(format!("{file} is not TOML: {error}")))?;
                let section = if registry == "crates" {
                    "package"
                } else {
                    "project"
                };
                if registry == "pypi"
                    && table
                        .get("project")
                        .and_then(|project| project.get("dynamic"))
                        .and_then(|dynamic| dynamic.as_array())
                        .is_some_and(|names| names.iter().any(|n| n.as_str() == Some("version")))
                {
                    return Err(failure(format!(
                        "{file} declares dynamic = [\"version\"]: a release reads a literal [project] version"
                    )));
                }
                (
                    string_at(&table, &[section, "name"]).map(str::to_owned),
                    string_at(&table, &[section, "version"]).map(str::to_owned),
                )
            }
        };
        let (Some(name), Some(found_version)) = (name, found_version) else {
            return Err(failure(format!(
                "{file} holds no literal name and version (a workspace-inherited or dynamic version cannot be released)"
            )));
        };
        found.push(Package {
            registry,
            dir: dir.to_owned(),
            name,
            file,
            version: found_version,
        });
    }
    Ok(found)
}

/// Every package must carry the release version; the message names all of them.
fn agree(packages: &[Package], release_version: &str) -> Result<()> {
    if packages.iter().all(|p| p.version == release_version) {
        return Ok(());
    }
    let mut message = format!("the packages do not carry the release version {release_version}:");
    for package in packages {
        message.push_str(&format!(" {} says {};", package.file, package.version));
    }
    message.push_str(" bump them together before the release");
    Err(failure(message))
}

/// PyPI's file-name form of a project name: lower case, every run of `-`, `_` and `.` as one `_` (PEP 503's
/// normalisation with `_`, which the build backends use for the sdist and wheel names).
pub(crate) fn normalised(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut in_run = false;
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !in_run {
                out.push('_');
            }
            in_run = true;
        } else {
            out.push(c.to_ascii_lowercase());
            in_run = false;
        }
    }
    out
}

/// The npm tarball name: a scoped `@scope/name` becomes `scope-name`.
fn tarball_stem(name: &str) -> String {
    name.trim_start_matches('@').replace('/', "-")
}

/// A JSR package name: `@scope/name`, neither part empty, no further `/`, no `..`.
fn valid_jsr_name(name: &str) -> bool {
    let Some((scope, rest)) = name.split_once('/') else {
        return false;
    };
    let Some(scope) = scope.strip_prefix('@') else {
        return false;
    };
    !scope.is_empty()
        && !rest.is_empty()
        && !rest.contains('/')
        && !name.contains("..")
        && !scope.contains('.')
}

/// The file a jsr package must leave: `<scope>-<name>-<version>.jsr.tar.gz` (the `@` dropped, the `/` a `-`).
fn jsr_file_name(name: &str, version: &str) -> String {
    format!("{}-{version}.jsr.tar.gz", tarball_stem(name))
}

pub(crate) fn jsr_tarball_stem(name: &str) -> String {
    tarball_stem(name)
}

/// The files `package` must leave, exactly.
fn expected(package: &Package) -> Vec<String> {
    let v = &package.version;
    match package.registry {
        "crates" => vec![format!("{}-{v}.crate", package.name)],
        "npm" => vec![format!("{}-{v}.tgz", tarball_stem(&package.name))],
        "jsr" => vec![jsr_file_name(&package.name, v)],
        _ => {
            let norm = normalised(&package.name);
            vec![
                format!("{norm}-{v}.tar.gz"),
                format!("{norm}-{v}-py3-none-any.whl"),
            ]
        }
    }
}

/// The files of `dir` must be exactly `expected` (a tool's own `.gitignore` marker aside). A platform wheel, a second
/// tarball or a stray file is refused by name.
fn exact_files(dir: &Path, expected: &[String], what: &str) -> Result<()> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name != ".gitignore" {
            found.push(name);
        }
    }
    found.sort();
    let mut wanted = expected.to_vec();
    wanted.sort();
    if found == wanted {
        return Ok(());
    }
    let unexpected: Vec<&String> = found.iter().filter(|n| !wanted.contains(n)).collect();
    let missing: Vec<&String> = wanted.iter().filter(|n| !found.contains(n)).collect();
    Err(failure(format!(
        "{what} left {} where {} was expected (unexpected: {unexpected:?}, missing: {missing:?}); a native wheel is a binary with platforms, not a library pack",
        found.join(", "),
        wanted.join(", ")
    )))
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// The `uv build` of a PyPI package. `--require-hashes` (not `--require-build-hashes`) is the flag both the
/// uv a runner provisions (0.12) and later versions read; the build constraints must still carry hashes.
fn uv_build_argv(out_dir: &str) -> Vec<String> {
    argv(&[
        "uv",
        "build",
        "--no-config",
        "--build-constraints",
        BUILD_CONSTRAINTS,
        "--require-hashes",
        "--out-dir",
        out_dir,
        ".",
    ])
}

// ---------- the JSR tarball: what `deno publish` uploads, made reproducibly ----------
//
// `deno publish` and `deno pack` run the jsr CLI (deno's cli/tools/jsr_cli.rs), whose publish path is the
// authority for what JSR receives (jsr-io/cli: publish/paths.rs, publish/tar.rs, publish/mod.rs):
//
// - The file list is the package config's publish patterns (to_publish_config: top-level `exclude` first, then
//   `publish.exclude`; `publish.include` when present), collected with a walker that skips `.git` and
//   `node_modules` directories and the one resolved workspace vendor directory (`resolve_vendor_dir`:
//   `<workspace-root>/vendor` when the workspace root config sets `vendor = true`, the package-local
//   `vendor` exclude from `resolve_exclude_patterns` when the package config itself sets it), honours the
//   `.gitignore` files of the package and its ancestors up to a `.git` boundary (an explicitly included
//   path overrides them), warns and skips symlinks, and drops `.DS_Store` and `.gitignore` files
//   themselves. The config file is force-included, and a licence file is force-included at `/LICENSE`
//   when the package names none and one exists in the package or workspace root. Publish globs match
//   case-insensitively (deno_config's glob engine options: `case_sensitive: false`).
// - The tarball holds those files at `./<path>` entries (GNU tar, no directory entries), with the contents
//   deno publish would upload: JS/TS modules have their specifiers unfurled (import-map and package.json
//   mappings rewritten to `jsr:`/`npm:`/`node:` or the resolved relative specifier, JSX pragmas injected);
//   other files are stored verbatim. Reproducing the unfurling needs deno's resolver and module graph, which
//   this build does not run: the files here are stored verbatim. A package that needs unfurling therefore is
//   not the tarball deno publish would make byte for byte — but JSR stores and compares the published files
//   per file (the version manifest's per-path sha256, verify_version_manifest in publish/mod.rs), and cidr
//   uploads this file byte for byte and compares those per-file digests, so a package whose modules need no
//   unfurling (relative, `jsr:`, `npm:` and `node:` specifiers, which unfurl unchanged) collects exactly the
//   files and contents JSR holds. To keep that promise honest the pack refuses a module that carries any
//   bare specifier: deno resolves one through an import map (`imports`/`importMap` in the package config,
//   a workspace root's it inherits, or an ancestor `package.json`) and unfurls it, and without any
//   resolver deno publish refuses a bare specifier anyway.
// - Entry order in deno's tarball is the walker's order; this build sorts entries, so two packs of a commit
//   are byte-identical (the contract's reproducibility: sorted entries, fixed mtime from SOURCE_DATE_EPOCH,
//   fixed uid/gid/mode, a gzip header with no name and mtime 0). JSR compares per-file digests of the entries,
//   not the tarball's byte order, so a sorted tarball carries the same files JSR stores.
// - Paths must be valid package paths (jsr-io/cli publish/paths.rs: at most 160 characters, ASCII
//   alphanumerics and `$()+ -.@[]_{}~`, no dot segments, no trailing dot, no Windows reserved names);
//   an invalid collected path is refused here instead of diagnosed.

/// A license file name a publish tarball force-includes (jsr-io/cli publish/mod.rs).
const LICENSE_NAMES: [&str; 12] = [
    "LICENSE",
    "LICENSE.md",
    "LICENSE.txt",
    "LICENCE",
    "LICENCE.md",
    "LICENCE.txt",
    "COPYING",
    "COPYING.md",
    "COPYING.txt",
    "COPYING.LESSER",
    "COPYING.LESSER.md",
    "COPYING.LESSER.txt",
];

/// The publish patterns of a package config: top-level `exclude` (with `vendor = true` adding `vendor/`,
/// as deno's resolve_exclude_patterns does), then `publish.include`/`publish.exclude`.
fn jsr_patterns(config: &serde_json::Value) -> Result<(Option<Vec<String>>, Vec<String>)> {
    fn strings(value: Option<&serde_json::Value>, what: &str) -> Result<Vec<String>> {
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        let items = value
            .as_array()
            .ok_or_else(|| failure(format!("{what} must be a list of strings")))?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(
                item.as_str()
                    .ok_or_else(|| failure(format!("{what} must be a list of strings")))?
                    .to_owned(),
            );
        }
        Ok(out)
    }
    let mut exclude = strings(config.get("exclude"), "exclude")?;
    if config.get("vendor").and_then(|v| v.as_bool()) == Some(true) {
        exclude.push("vendor".to_owned());
    }
    let publish = config.get("publish");
    let include = match publish.and_then(|p| p.get("include")) {
        None => None,
        some => Some(strings(some, "publish.include")?),
    };
    exclude.extend(strings(
        publish.and_then(|p| p.get("exclude")),
        "publish.exclude",
    )?);
    Ok((include, exclude))
}

/// One collected file of a JSR package: its path relative to the package directory (`/`-joined) and
/// the bytes to store.
#[derive(Debug)]
struct JsrFile {
    rel: String,
    bytes: Vec<u8>,
}

struct JsrWalk<'a> {
    pkg_rel: &'a str,
    chain: &'a [(String, Vec<String>)],
    include: &'a Option<Vec<String>>,
    exclude: &'a [String],
    /// The workspace vendor directory to skip, as an absolute path in the staged tree, when deno
    /// resolves one (see `collect_jsr_files`); `None` skips no vendor directory this way.
    vendor_dir: Option<&'a Path>,
}

/// Whether `pattern` (a deno publish pattern: a path or a glob, optionally negated with `!`) matches the
/// `/`-joined relative `path` (and `is_dir`). Mirrors deno_config's PathOrPattern: a plain path matches
/// itself and everything under it; a glob with `*`/`?` matches with `**` a whole segment, `*` within a
/// segment, and a leading dot matched only by a literal dot.
fn jsr_pattern_matches(pattern: &str, path: &str, _is_dir: bool) -> bool {
    let pattern = pattern.trim_end_matches('/');
    let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
    if pattern.contains(['*', '?']) {
        // `*` does not cross `/`, `**` as a whole segment crosses any number.
        glob_match(pattern, path)
    } else {
        // A plain path matches itself and everything under it, case-insensitively
        // (deno_config's PathOrPattern matching, via the glob engine's options).
        path.eq_ignore_ascii_case(pattern)
            || path
                .get(..pattern.len() + 1)
                .is_some_and(|head| head.eq_ignore_ascii_case(&format!("{pattern}/")))
    }
}

/// Segment-wise glob with `*`/`?` in a segment and `**` as a whole segment (deno's glob crate options).
fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let segs: Vec<&str> = path.split('/').collect();
    glob_segments(&pat, &segs)
}

fn glob_segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => {
            // `**` matches any number of segments, but not a hidden (dot) segment unless the next
            // pattern segment literally starts with a dot.
            let next_hidden_ok = rest
                .first()
                .is_some_and(|s| s.starts_with('.') && !s.contains(['*', '?']));
            (0..=path.len()).any(|skip| {
                let hidden = path[..skip]
                    .iter()
                    .any(|s| s.starts_with('.') && *s != "." && *s != "..");
                (!hidden || next_hidden_ok) && glob_segments(rest, &path[skip..])
            })
        }
        Some((first, rest)) => {
            !path.is_empty() && segment_glob(first, path[0]) && glob_segments(rest, &path[1..])
        }
    }
}

fn segment_glob(pattern: &str, text: &str) -> bool {
    if text.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    // ASCII case-insensitive, as deno's glob engine matches (case_sensitive: false).
    let lowered = text.to_ascii_lowercase();
    let text = lowered.as_str();
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn path_under(pattern: &str, rel: &str) -> bool {
    rel == pattern || rel.starts_with(&format!("{pattern}/"))
}

/// Whether a `.gitignore` pattern matches `rel` (relative to the gitignore's own directory), following
/// gitignore rules: a pattern with a `/` is anchored, without one it matches any segment; `*` within a
/// segment, `**` across segments; a trailing `/` matches directories only; `!` negates (handled by the
/// caller, which applies patterns in order). Matching is case-insensitive, as deno's `ignore` crate is
/// configured for publish collection (case-insensitive on every filesystem, so a pack made on one OS
/// names the files another OS's publish would name).
fn gitignore_matches(pattern: &str, rel: &str, is_dir: bool) -> bool {
    let pattern = pattern.trim_end_matches('/');
    if pattern.is_empty() {
        return false;
    }
    if let Some(prefix) = pattern.strip_suffix("/**") {
        return path_under(&prefix.to_ascii_lowercase(), &rel.to_ascii_lowercase());
    }
    if pattern.contains('/') {
        let anchored = pattern.trim_start_matches('/');
        if anchored.contains(['*', '?']) {
            return glob_match(anchored, rel)
                || (is_dir && glob_match(&format!("{anchored}/**"), rel));
        }
        return path_under(&anchored.to_ascii_lowercase(), &rel.to_ascii_lowercase());
    }
    // No slash: match any single segment.
    let _ = is_dir;
    rel.split('/').any(|seg| segment_glob(pattern, seg))
}

/// The `.gitignore` rules above a package directory, within the repository, as deno's GitIgnoreTree
/// resolves them: ancestors up to (but not past) a directory holding `.git`, each directory's rules
/// applying to paths under it. `base` is the package directory; returns the chain of
/// (directory relative to the repository root as `/`-joined, its patterns in order).
fn gitignore_chain(repo_root: &Path, pkg_dir: &Path) -> Vec<(String, Vec<String>)> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut at = Some(pkg_dir.to_path_buf());
    while let Some(dir) = at {
        dirs.push(dir.clone());
        if dir.join(".git").exists() {
            break;
        }
        if dir == repo_root {
            break;
        }
        at = dir.parent().map(Path::to_path_buf);
    }
    dirs.reverse();
    let mut chain = Vec::new();
    for dir in dirs {
        let Ok(text) = fs::read_to_string(dir.join(".gitignore")) else {
            continue;
        };
        let rel_dir = dir
            .strip_prefix(repo_root)
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        let patterns = text
            .lines()
            .map(|l| l.trim_end())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect();
        chain.push((rel_dir, patterns));
    }
    chain
}

/// Whether `rel` (the path relative to the repository root, `/`-joined) is gitignored by `chain`
/// (outermost first; a later whitelist undoes an earlier ignore, and vice versa).
fn gitignored(chain: &[(String, Vec<String>)], rel: &str, is_dir: bool) -> bool {
    let mut ignored = false;
    for (dir, patterns) in chain {
        let under = if dir.is_empty() {
            rel.to_owned()
        } else if let Some(stripped) = rel.strip_prefix(&format!("{dir}/")) {
            stripped.to_owned()
        } else if rel == dir {
            String::new()
        } else {
            continue;
        };
        if under.is_empty() && !dir.is_empty() {
            continue;
        }
        for pattern in patterns {
            let (negated, pat) = match pattern.strip_prefix('!') {
                Some(p) => (true, p),
                None => (false, pattern.as_str()),
            };
            if pat.ends_with('/')
                && !is_dir
                && !gitignore_matches(pat.trim_end_matches('/'), &under, false)
            {
                continue;
            }
            if gitignore_matches(pat, &under, is_dir) {
                ignored = !negated;
            }
        }
    }
    ignored
}

/// Whether a relative package path is a valid JSR package path (jsr-io/cli publish/paths.rs).
fn valid_package_path(rel: &str) -> Result<()> {
    let path = format!("/{rel}");
    if path.len() > 160 {
        return Err(failure(format!(
            "pack jsr: {rel:?} is not a valid package path (over 160 characters)"
        )));
    }
    const RESERVED: [&str; 22] = [
        "aux", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1",
        "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9", "nul", "prn", "con",
    ];
    for component in rel.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(failure(format!(
                "pack jsr: {rel:?} is not a valid package path (empty or dot component)"
            )));
        }
        if component.ends_with('.') {
            return Err(failure(format!(
                "pack jsr: {rel:?} is not a valid package path (component ends in a dot)"
            )));
        }
        for c in component.chars() {
            let ok = c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '$' | '(' | ')' | '+' | '-' | '.' | '@' | '[' | ']' | '_' | '{' | '}' | '~'
                );
            if !ok {
                return Err(failure(format!(
                    "pack jsr: {rel:?} is not a valid package path (character {c:?})"
                )));
            }
        }
        let base = component.rsplit_once('.').map_or(component, |(b, _)| b);
        if RESERVED.contains(&base.to_ascii_lowercase().as_str()) {
            return Err(failure(format!(
                "pack jsr: {rel:?} is not a valid package path (Windows reserved name {component:?})"
            )));
        }
    }
    Ok(())
}

/// The module media types whose specifiers deno publish unfurls (module_content.rs).
fn unfurlable(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let lower = name.to_ascii_lowercase();
    [
        ".js", ".jsx", ".mjs", ".cjs", ".ts", ".mts", ".cts", ".d.ts", ".dmts", ".dcts", ".tsx",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// Whether a module carries a bare specifier the pack cannot unfurl: any import/export/dynamic-import/
/// require specifier that is neither relative, nor `jsr:`/`npm:`/`node:`/`data:`/`http(s):`, nor a bare
/// Node builtin. This scans always: deno also resolves a bare specifier through an `importMap` in
/// deno.json, through a workspace root's `imports`/`importMap` that a member inherits, and through an
/// ancestor package.json, and without any resolver deno publish refuses a bare specifier anyway, so
/// refusing earlier loses nothing. Where a resolver exists deno publish would rewrite the specifier
/// (unfurl it); storing the file verbatim would not be the uploaded content, so the pack refuses it
/// naming the file and specifier. This is a lexical scan of string literals in specifier positions
/// (quotes after `from`, `import`, `import(`, `export ... from`, `require(`, `import.meta.resolve(`),
/// not a parse: it errs on the side of refusing a quoted relative-looking string it cannot place.
fn check_unfurlable(rel: &str, text: &str) -> Result<()> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        // Find a quote that ends a specifier position.
        let opens = bytes[i] == b'"' || bytes[i] == b'\'';
        // A template literal only counts for a dynamic import prefix; keep it simple: skip backticks.
        if !opens {
            i += 1;
            continue;
        }
        let quote = bytes[i];
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != quote {
            if bytes[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let literal = &text[start..j];
        // Look back for a specifier keyword before the quote.
        let before = &text[..i];
        let trimmed = before.trim_end();
        let is_specifier = ["from", "import", "require", "resolve"].iter().any(|kw| {
            trimmed.ends_with(kw)
                && trimmed[..trimmed.len() - kw.len()]
                    .chars()
                    .last()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
        }) || trimmed.ends_with("import(")
            || trimmed.ends_with("require(");
        if is_specifier && !literal.is_empty() {
            let bare = !literal.starts_with(['.', '/'])
                && !literal.starts_with("jsr:")
                && !literal.starts_with("npm:")
                && !literal.starts_with("node:")
                && !literal.starts_with("data:")
                && !literal.starts_with("http://")
                && !literal.starts_with("https://")
                && !literal.starts_with("file://");
            // A bare Node builtin ("fs", "path") unfurls to node:<name>; storing it verbatim is not
            // byte-identical either, but node builtins without the prefix occur only in npm projects.
            if bare && !literal.contains("://") {
                return Err(failure(format!(
                    "pack jsr: {rel} imports {literal:?}, a bare specifier resolved by an import map or package.json: deno publish would rewrite it (unfurl) and this pack stores files verbatim, so the package is not the tarball deno publish uploads; use a jsr:, npm: or relative specifier"
                )));
            }
        }
        i = j + 1;
    }
    Ok(())
}

/// Does the staged tree hold a deno workspace above `pkg_dir` (a `deno.json`/`deno.jsonc`/`jsr.json`/
/// `jsr.jsonc` or `package.json` with `workspaces` at or above the package, up to `repo_stage`)?
/// The ancestor holding it is the workspace root deno resolves a vendor directory from.
fn workspace_root(repo_stage: &Path, pkg_dir: &Path) -> Option<PathBuf> {
    let mut at = Some(pkg_dir.to_path_buf());
    while let Some(dir) = at {
        if JSR_CONFIG_NAMES.iter().any(|n| dir.join(n).is_file())
            && (dir.join("deno.json").is_file()
                || dir.join("deno.jsonc").is_file()
                || jsr_config_has_workspace(&dir))
        {
            return Some(dir);
        }
        if dir.join("package.json").is_file() {
            if let Ok(text) = fs::read_to_string(dir.join("package.json")) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                    if json.get("workspaces").is_some() {
                        return Some(dir);
                    }
                }
            }
        }
        if dir == repo_stage {
            break;
        }
        at = dir.parent().map(Path::to_path_buf);
    }
    None
}

fn jsr_config_has_workspace(dir: &Path) -> bool {
    for name in ["jsr.json", "jsr.jsonc", "deno.json", "deno.jsonc"] {
        let Ok(text) = fs::read_to_string(dir.join(name)) else {
            continue;
        };
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&strip_json_comments(&text)) {
            if json.get("workspace").is_some() || json.get("workspaces").is_some() {
                return true;
            }
        }
    }
    false
}

fn workspace_vendor_true(repo_stage: &Path, pkg_dir: &Path) -> Option<bool> {
    let root = workspace_root(repo_stage, pkg_dir)?;
    for name in ["deno.json", "deno.jsonc", "jsr.json", "jsr.jsonc"] {
        let Ok(text) = fs::read_to_string(root.join(name)) else {
            continue;
        };
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&strip_json_comments(&text)) {
            if let Some(v) = json.get("vendor").and_then(|v| v.as_bool()) {
                return Some(v);
            }
        }
    }
    None
}

/// Collect the files of a JSR package directory as deno publish does, from `pkg_dir` (the staged clean
/// checkout's directory) within `repo_stage` (the staged repository root), and read their bytes: the
/// config's publish include/exclude over the top-level exclude, `.gitignore` chains, `.git`/`node_modules`
/// directory skips, the one resolved workspace vendor directory when deno resolves one (see below),
/// `.DS_Store`/`.gitignore` file skips, the force-included config file, and a force-included licence at
/// `/LICENSE` (from the package or the staged repository root) when none is collected and the config
/// names no `license`. Symlinks are skipped with one warning line each to stderr (deno publish warns
/// and ignores them), as are non-regular files.
///
/// Vendor, exactly as deno resolves it (`resolve_vendor_dir` in deno_config's
/// workspace/discovery.rs, fed to the publish walker's `set_vendor_folder`): when the workspace
/// config (the root config of the workspace containing the package, or the package's own config when
/// it is not in a workspace) sets `vendor = true`, the vendor directory is `<that config's directory>/
/// vendor` — one absolute path, compared by equality in the walker, not a name: a directory named
/// `vendor` anywhere else in the package is collected. When `vendor` is not `true` there is no vendor
/// folder to skip. A package-local `vendor = true` additionally puts the plain `vendor` exclude into
/// the package config's own publish patterns (`resolve_exclude_patterns`), which excludes the
/// package-local `vendor/` through the normal last-match-wins exclude rules (a later `!vendor`
/// re-includes it) — that is the only exclude-based vendor skip, and it is in `jsr_patterns`.
fn collect_jsr_files(
    repo_stage: &Path,
    pkg_dir: &Path,
    config: &serde_json::Value,
    config_rel: &str,
) -> Result<Vec<JsrFile>> {
    let (include, exclude) = jsr_patterns(config)?;
    let pkg_rel = pkg_dir
        .strip_prefix(repo_stage)
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    let chain = gitignore_chain(repo_stage, pkg_dir);
    // The one vendor folder deno's walker skips: <workspace root>/vendor when the workspace (root)
    // config sets vendor = true, the package's own vendor directory being that path when the package
    // is its own root. Inside the package it is <pkg>/vendor; a root above the package puts it
    // outside the walk, where it is simply never reached.
    let vendor_dir: Option<PathBuf> = if workspace_vendor_true(repo_stage, pkg_dir) == Some(true) {
        workspace_root(repo_stage, pkg_dir).map(|root| root.join("vendor"))
    } else {
        None
    };
    let mut files: Vec<JsrFile> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    fn walk(
        dir: &Path,
        rel_dir: &str,
        ctx: &JsrWalk,
        files: &mut Vec<JsrFile>,
        seen: &mut Vec<String>,
    ) -> Result<()> {
        let pkg_rel = ctx.pkg_rel;
        let chain = ctx.chain;
        let include = ctx.include;
        let exclude: &[String] = ctx.exclude;
        let entries = fs::read_dir(dir)
            .map_err(|error| failure(format!("pack jsr cannot read {}: {error}", dir.display())))?;
        let mut names: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| failure(format!("pack jsr: {error}")))?;
            names.push((
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            ));
        }
        names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path) in names {
            let rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            let meta = fs::symlink_metadata(&path).map_err(|error| {
                failure(format!("pack jsr cannot read {}: {error}", path.display()))
            })?;
            let is_dir = meta.is_dir();
            let is_file = meta.file_type().is_file();
            if meta.file_type().is_symlink() {
                eprintln!("warning: pack jsr: skipping symlink {rel}");
                continue;
            }
            if !is_dir && !is_file {
                continue;
            }
            if is_dir && (name == ".git" || name.eq_ignore_ascii_case("node_modules")) {
                continue;
            }
            // The one resolved vendor folder (deno's set_vendor_folder): an absolute path
            // equality, not a name — a `vendor` directory elsewhere is collected.
            if is_dir && ctx.vendor_dir.is_some_and(|vendor| path == *vendor) {
                continue;
            }
            // Include/exclude decide files; a directory is entered when an include could match under it
            // or no include confines the walk, and not skipped merely for being excluded unless nothing
            // under it can be re-included by a later negated exclude.
            let repo_rel = if pkg_rel.is_empty() {
                rel.clone()
            } else {
                format!("{pkg_rel}/{rel}")
            };
            let ignored = gitignored(chain, &repo_rel, is_dir);
            if is_dir {
                let excluded_dir = exclude
                    .iter()
                    .rev()
                    .any(|p| !p.starts_with('!') && jsr_pattern_matches(p, &rel, true))
                    && !exclude.iter().any(|p| {
                        p.starts_with('!')
                            && jsr_pattern_matches(p.trim_start_matches('!'), &rel, true)
                    });
                if !excluded_dir {
                    walk(&path, &rel, ctx, files, seen)?;
                }
                continue;
            }
            if name == ".DS_Store" || name == ".gitignore" {
                continue;
            }
            // Publish patterns, in deno's order: include is a closed set for files; excludes are applied
            // last-match-wins over the merged list (top-level first, then publish.exclude).
            let mut matched = match include {
                None => true,
                Some(inc) => inc.iter().any(|p| {
                    let (neg, pat) = match p.strip_prefix('!') {
                        Some(rest) => (true, rest),
                        None => (false, p.as_str()),
                    };
                    !neg && jsr_pattern_matches(pat, &rel, false)
                }),
            };
            if matched {
                for pattern in exclude {
                    let (negated, pat) = match pattern.strip_prefix('!') {
                        Some(rest) => (true, rest),
                        None => (false, pattern.as_str()),
                    };
                    if jsr_pattern_matches(pat, &rel, false) {
                        matched = negated;
                    }
                }
            }
            if !matched {
                continue;
            }
            // Gitignore: an explicitly included plain path overrides it (deno's GitIgnoreTree include_paths).
            let explicitly_included = include.as_ref().is_some_and(|inc| {
                inc.iter().any(|p| {
                    !p.starts_with('!')
                        && !p.contains(['*', '?'])
                        && jsr_pattern_matches(p, &rel, false)
                })
            });
            if ignored && !explicitly_included {
                continue;
            }
            if seen.contains(&rel) {
                continue;
            }
            seen.push(rel.clone());
            let bytes = fs::read(&path).map_err(|error| {
                failure(format!("pack jsr cannot read {}: {error}", path.display()))
            })?;
            files.push(JsrFile { rel, bytes });
        }
        Ok(())
    }

    let ctx = JsrWalk {
        pkg_rel: &pkg_rel,
        chain: &chain,
        include: &include,
        exclude: &exclude,
        vendor_dir: vendor_dir.as_deref(),
    };
    walk(pkg_dir, "", &ctx, &mut files, &mut seen)?;

    // The config file is force-included even when a pattern excludes it.
    if !files.iter().any(|f| f.rel == config_rel) {
        let path = pkg_dir.join(config_rel);
        let bytes = fs::read(&path).map_err(|error| {
            failure(format!("pack jsr cannot read {}: {error}", path.display()))
        })?;
        files.push(JsrFile {
            rel: config_rel.to_owned(),
            bytes,
        });
        seen.push(config_rel.to_owned());
    }
    // A licence file force-included at /LICENSE when none is collected and the config names no license.
    let names_license = config
        .get("license")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());
    let has_license = files.iter().any(|f| {
        let base = f.rel.rsplit('/').next().unwrap_or(&f.rel);
        LICENSE_NAMES.iter().any(|n| base.eq_ignore_ascii_case(n))
    });
    if !names_license && !has_license {
        for dir in [pkg_dir.to_path_buf(), repo_stage.to_path_buf()] {
            let mut found = None;
            for name in LICENSE_NAMES {
                let candidate = dir.join(name);
                if candidate.is_file() && !candidate.is_symlink() {
                    found = Some(candidate);
                    break;
                }
            }
            if let Some(path) = found {
                if dir == repo_stage && pkg_dir != repo_stage {
                    // The workspace-root licence is stored at /LICENSE, not at its repository path.
                    let bytes = fs::read(&path).map_err(|error| {
                        failure(format!("pack jsr cannot read {}: {error}", path.display()))
                    })?;
                    files.push(JsrFile {
                        rel: "LICENSE".to_owned(),
                        bytes,
                    });
                }
                // In the package directory the file was collected only if matched; if a pattern
                // excluded it, force-include it at its own path (deno publishes the resolved licence
                // file at /LICENSE only when it comes from outside the package; inside, it keeps
                // its collected path when collected and is otherwise still the resolved file).
                if dir == pkg_dir && !seen.iter().any(|r| r == "LICENSE") {
                    let base = path.file_name().unwrap().to_string_lossy().into_owned();
                    if !seen.contains(&base) {
                        let bytes = fs::read(&path).map_err(|error| {
                            failure(format!("pack jsr cannot read {}: {error}", path.display()))
                        })?;
                        files.push(JsrFile { rel: base, bytes });
                    }
                }
                break;
            }
        }
    }
    // Valid package paths, no case-insensitive duplicates, unfurlable modules stored verbatim.
    let mut lowered: Vec<String> = Vec::new();
    for file in &files {
        valid_package_path(&file.rel)?;
        let lower = file.rel.to_ascii_lowercase();
        if lowered.contains(&lower) {
            return Err(failure(format!(
                "pack jsr: {} and another collected file differ only in case (JSR package paths are case-insensitive)",
                file.rel
            )));
        }
        lowered.push(lower);
    }
    for file in &files {
        if unfurlable(&file.rel) {
            let text = String::from_utf8_lossy(&file.bytes);
            check_unfurlable(&file.rel, &text)?;
        }
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(files)
}

/// Gzip-compress `data` with flate2's pure-Rust backend at `Compression::default()`: the header
/// carries no file name and no comment, mtime 0, and the OS byte flate2 sets, so two packs of the
/// same tar bytes give identical bytes.
fn gzip_deterministic(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut out: Vec<u8> = Vec::new();
    let mut gz = flate2::GzBuilder::new()
        .mtime(0)
        .write(&mut out, flate2::Compression::default());
    gz.write_all(data)
        .map_err(|error| failure(format!("pack jsr cannot write the tarball: {error}")))?;
    gz.finish()
        .map_err(|error| failure(format!("pack jsr cannot finish the tarball: {error}")))?;
    Ok(out)
}

/// Write `<scope>-<name>-<version>.jsr.tar.gz` reproducibly: entries `./<rel>` in sorted order, GNU tar
/// headers with a fixed mtime (SOURCE_DATE_EPOCH), uid/gid 0, mode 0644, gzip header fixed.
fn write_jsr_tarball(files: &[JsrFile], mtime: u64, out_path: &Path) -> Result<()> {
    let mut tar_bytes: Vec<u8> = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for file in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(file.bytes.len() as u64);
            header.set_mtime(mtime);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("./{}", file.rel),
                    file.bytes.as_slice(),
                )
                .map_err(|error| failure(format!("pack jsr cannot write the tarball: {error}")))?;
        }
        builder
            .finish()
            .map_err(|error| failure(format!("pack jsr cannot finish the tarball: {error}")))?;
    }
    let gz = gzip_deterministic(&tar_bytes)?;
    fs::write(out_path, &gz).map_err(|error| {
        failure(format!(
            "pack jsr cannot write {}: {error}",
            out_path.display()
        ))
    })
}

/// The environment's value for `<prefix>_RELEASE_<suffix>`: `CIDR_RELEASE_DIR` wins over
/// `CCID_RELEASE_DIR` (cidr sets the first, the old flow the second).
fn release_value(environment: &crate::Environment, suffix: &str) -> Option<String> {
    value(environment, &format!("CIDR_RELEASE_{suffix}"))
        .filter(|v| !v.is_empty())
        .or_else(|| value(environment, &format!("CCID_RELEASE_{suffix}")).filter(|v| !v.is_empty()))
}

/// Run a pack check. Called with the release build's environment: the release is described by `CIDR_RELEASE_*`.
pub(crate) fn run(check: &Check, runner: &Runner) -> Result<()> {
    let need = |suffix: &str| {
        release_value(&runner.environment, suffix).ok_or_else(|| {
            failure(format!(
                "a pack check runs inside a release run: $CIDR_RELEASE_{suffix} is not set"
            ))
        })
    };
    let out = PathBuf::from(need("DIR")?);
    let release_version = need("VERSION")?;
    let commit = need("COMMIT")?;
    validate(check)?;
    // Everything that needs no tool first: the versions, the constraint file, the names.
    let packages = packages(&runner.root, check)?;
    agree(&packages, &release_version)?;
    for package in packages.iter().filter(|p| p.registry == "pypi") {
        let constraints = join(&package.dir, BUILD_CONSTRAINTS);
        if !runner.root.join(&constraints).is_file() {
            return Err(failure(format!(
                "pack pypi: {constraints} is missing: the build backend is pinned by hashes in that lock file (uv pip compile --universal --generate-hashes)"
            )));
        }
    }
    let wanted: Vec<(String, String)> = packages
        .iter()
        .flat_map(|p| expected(p).into_iter().map(move |f| (f, p.file.clone())))
        .collect();
    for (name, source) in &wanted {
        if out.join(name).exists() {
            return Err(failure(format!(
                "pack: {name} (from {source}) already exists in $CIDR_RELEASE_DIR"
            )));
        }
    }
    let epoch = runner
        .run(&argv(&["git", "log", "-1", "--format=%ct", &commit]), true)?
        .trim()
        .to_owned();
    let scratch = tempfile::Builder::new().prefix("ccid-pack-").tempdir_in(
        value(&runner.environment, "TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from),
    )?;
    let mut environment = runner.environment.clone();
    set(&mut environment, "SOURCE_DATE_EPOCH", &epoch);
    // The runner's own bun, uv and npm caches are shared by every job of the pool, and `prepack`, the build backend and the
    // dependency builds run from what they hold: a pack starts from empty caches of its own (gone with the scratch directory).
    // uv fetches no interpreter and uses none of its own managed ones (they sit in a directory the pool shares): the Python
    // it builds with is one the runner provides.
    for (name, directory) in [
        ("BUN_INSTALL_CACHE_DIR", "bun-cache"),
        ("UV_CACHE_DIR", "uv-cache"),
        ("npm_config_cache", "npm-cache"),
    ] {
        set(&mut environment, name, scratch.path().join(directory));
    }
    set(&mut environment, "UV_PYTHON_DOWNLOADS", "never");
    set(&mut environment, "UV_PYTHON_PREFERENCE", "only-system");
    // The clean source of the commit: untracked files cannot enter a package.
    let stage = scratch.path().join("source");
    let staged = packages.iter().any(|p| p.registry != "crates");
    if staged {
        fs::create_dir(&stage)?;
        let archive = scratch.path().join("source.tar");
        let archive_arg = archive.to_string_lossy().into_owned();
        runner.run(
            &argv(&[
                "git",
                "archive",
                "--format=tar",
                "--output",
                &archive_arg,
                &commit,
            ]),
            false,
        )?;
        runner.run(
            &argv(&["tar", "-xf", &archive_arg, "-C", &stage.to_string_lossy()]),
            false,
        )?;
    }
    let mut results: Vec<(PathBuf, String)> = Vec::new();
    for package in &packages {
        let made = scratch.path().join(package.registry);
        fs::create_dir(&made)?;
        let made_arg = made.to_string_lossy().into_owned();
        match package.registry {
            "crates" => {
                let target = scratch.path().join("cargo-target");
                let mut cargo_environment = environment.clone();
                set(
                    &mut cargo_environment,
                    "CARGO_TARGET_DIR",
                    target.as_os_str(),
                );
                let cargo = Runner::until(runner.root.clone(), cargo_environment, runner.deadline)?;
                let manifest = join(&package.dir, "Cargo.toml");
                cargo.run(
                    &argv(&["cargo", "fetch", "--locked", "--manifest-path", &manifest]),
                    false,
                )?;
                // Never --allow-dirty: the package must be what `cargo publish` uploads from the clean checkout.
                cargo.run(
                    &argv(&[
                        "cargo",
                        "package",
                        "--locked",
                        "--offline",
                        "--manifest-path",
                        &manifest,
                        "--package",
                        &package.name,
                    ]),
                    false,
                )?;
                for name in expected(package) {
                    fs::copy(target.join("package").join(&name), made.join(&name)).map_err(
                        |error| failure(format!("cargo package left no {name}: {error}")),
                    )?;
                }
            }
            "npm" => {
                let npm = Runner::until(
                    stage.join(&package.dir),
                    environment.clone(),
                    runner.deadline,
                )?;
                if npm.root.join("bun.lock").is_file() || npm.root.join("bun.lockb").is_file() {
                    npm.run(&argv(&["bun", "install", "--frozen-lockfile"]), false)?;
                } else if npm.root.join("package-lock.json").is_file() {
                    npm.run(
                        &argv(&["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"]),
                        false,
                    )?;
                } else {
                    return Err(failure(format!(
                        "pack npm: {} has no bun.lock or package-lock.json to install from",
                        package.dir
                    )));
                }
                // `prepack` runs here: it is the package's build.
                npm.run(
                    &argv(&["npm", "pack", "--offline", "--pack-destination", &made_arg]),
                    false,
                )?;
                exact_files(&made, &expected(package), "npm pack")?;
                let tarball = made.join(&expected(package)[0]);
                let inside = npm.run(
                    &argv(&[
                        "tar",
                        "-xOzf",
                        &tarball.to_string_lossy(),
                        "package/package.json",
                    ]),
                    true,
                )?;
                let json: serde_json::Value = serde_json::from_str(&inside).map_err(|error| {
                    failure(format!("the npm tarball holds no package.json: {error}"))
                })?;
                let pair = |name: &str| {
                    json.get(name)
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned()
                };
                if pair("name") != package.name || pair("version") != package.version {
                    return Err(failure(format!(
                        "the npm tarball is {} {}, {} says {} {}",
                        pair("name"),
                        pair("version"),
                        package.file,
                        package.name,
                        package.version
                    )));
                }
            }
            "jsr" => {
                // From the clean checkout (git archive), never the working tree: untracked files
                // cannot enter the package, as for npm and pypi above (staged is always true here:
                // a jsr package is never "crates").
                let pkg_stage = stage.join(&package.dir);
                let config_rel = package
                    .file
                    .rsplit('/')
                    .next()
                    .unwrap_or(package.file.as_str())
                    .to_owned();
                let config_path = pkg_stage.join(&config_rel);
                let text = fs::read_to_string(&config_path).map_err(|error| {
                    failure(format!("pack cannot read {}: {error}", package.file))
                })?;
                let config: serde_json::Value = serde_json::from_str(&strip_json_comments(&text))
                    .map_err(|error| {
                    failure(format!("{} is not JSON: {error}", package.file))
                })?;
                let files = collect_jsr_files(&stage, &pkg_stage, &config, &config_rel)?;
                let mtime: u64 = epoch.parse().unwrap_or(0);
                let out_file = made.join(&expected(package)[0]);
                write_jsr_tarball(&files, mtime, &out_file)?;
                exact_files(&made, &expected(package), "pack jsr")?;
            }
            _ => {
                let pypi = Runner::until(
                    stage.join(&package.dir),
                    environment.clone(),
                    runner.deadline,
                )?;
                pypi.run(&uv_build_argv(&made_arg), false)?;
                exact_files(&made, &expected(package), "uv build")?;
            }
        }
        for name in expected(package) {
            results.push((made.join(&name), name));
        }
    }
    // Only after every package is made does anything reach the release directory.
    for (from, name) in results {
        fs::copy(&from, out.join(&name)).map_err(|error| {
            failure(format!(
                "pack cannot place {name} in $CIDR_RELEASE_DIR: {error}"
            ))
        })?;
        eprintln!("ccid pack: {name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(crates: Option<&str>, npm: Option<&str>, pypi: Option<&str>) -> Check {
        check4(crates, npm, None, pypi)
    }

    fn check4(
        crates: Option<&str>,
        npm: Option<&str>,
        jsr: Option<&str>,
        pypi: Option<&str>,
    ) -> Check {
        Check {
            kind: KIND.into(),
            crates: crates.map(str::to_owned),
            npm: npm.map(str::to_owned),
            jsr: jsr.map(str::to_owned),
            pypi: pypi.map(str::to_owned),
            ..Check::default()
        }
    }

    #[test]
    fn the_accepted_shapes_and_every_refusal() {
        assert!(validate(&check(Some("."), Some("js/@s/p"), Some("py"))).is_ok());
        assert!(validate(&check(None, None, Some("py"))).is_ok());
        assert!(validate(&check4(None, None, Some("js"), None)).is_ok());
        assert!(validate(&check4(
            Some("."),
            Some("js/@s/p"),
            Some("js/@s/p"),
            Some("py")
        ))
        .is_ok());
        for bad in [
            check(None, None, None),
            check(Some("/abs"), None, None),
            check(Some("../up"), None, None),
            check(None, Some("a/../b"), None),
            check(None, None, Some("")),
        ] {
            assert!(validate(&bad).is_err(), "{bad:?}");
        }
        // A pack takes no command, no cache key and no other kind's key.
        let mut with_commands = check(Some("."), None, None);
        with_commands.commands = vec![vec!["true".into()]];
        assert!(validate(&with_commands).is_err());
        let mut cached = check(Some("."), None, None);
        cached.cache_inputs = Some(vec!["src/**".into()]);
        assert!(validate(&cached).is_err());
        let mut tools = check(Some("."), None, None);
        tools.cache_tools = vec![vec!["cargo".into(), "--version".into()]];
        assert!(validate(&tools).is_err());
    }

    #[test]
    fn the_directory_keys_belong_to_kind_pack_only() {
        let mut stray = Check {
            kind: "commands".into(),
            commands: vec![vec!["true".into()]],
            ..Check::default()
        };
        stray.crates = Some(".".into());
        assert!(crate::checks::validate_check(&stray).is_err());
        assert!(crate::checks::validate_check(&check(Some("."), None, None)).is_ok());
    }

    #[test]
    fn the_registries_follow_the_keys() {
        assert_eq!(
            registries(&check(Some("."), None, Some("py"))),
            vec![release::Registry::Crates, release::Registry::Pypi]
        );
        assert_eq!(
            registries(&check4(Some("."), Some("js"), Some("js"), Some("py"))),
            vec![
                release::Registry::Crates,
                release::Registry::Npm,
                release::Registry::Jsr,
                release::Registry::Pypi
            ]
        );
    }

    #[test]
    fn the_file_names_follow_each_registrys_rule() {
        let package = |registry: &'static str, name: &str| Package {
            registry,
            dir: ".".into(),
            name: name.into(),
            file: "f".into(),
            version: "1.2.0".into(),
        };
        assert_eq!(
            expected(&package("crates", "cgreet")),
            ["cgreet-1.2.0.crate"]
        );
        assert_eq!(
            expected(&package("npm", "@corbet-labs/cgreet")),
            ["corbet-labs-cgreet-1.2.0.tgz"]
        );
        assert_eq!(expected(&package("npm", "plain")), ["plain-1.2.0.tgz"]);
        assert_eq!(
            expected(&package("jsr", "@corbet-labs/cgreet")),
            ["corbet-labs-cgreet-1.2.0.jsr.tar.gz"]
        );
        assert_eq!(
            expected(&package("pypi", "My-Pkg.Name")),
            [
                "my_pkg_name-1.2.0.tar.gz",
                "my_pkg_name-1.2.0-py3-none-any.whl"
            ]
        );
    }

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        dir
    }

    #[test]
    fn versions_are_read_from_each_manifest_and_must_agree() {
        let dir = tree(&[
            (
                "Cargo.toml",
                "[package]\nname = \"demo\"\nversion = \"1.2.0\"\n",
            ),
            (
                "js/package.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.2.0\"}",
            ),
            (
                "py/pyproject.toml",
                "[project]\nname = \"demo\"\nversion = \"1.2.1\"\n",
            ),
        ]);
        let found = packages(dir.path(), &check(Some("."), Some("js"), Some("py"))).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(found[1].name, "@s/demo");
        let refusal = agree(&found, "1.2.0").unwrap_err().to_string();
        assert!(
            refusal.contains("py/pyproject.toml says 1.2.1"),
            "{refusal}"
        );
        assert!(refusal.contains("Cargo.toml says 1.2.0"), "{refusal}");
        assert!(agree(&found[..2], "1.2.0").is_ok());
    }

    #[test]
    fn an_inherited_or_dynamic_version_is_refused() {
        let inherited = tree(&[(
            "Cargo.toml",
            "[package]\nname = \"d\"\nversion.workspace = true\n",
        )]);
        assert!(packages(inherited.path(), &check(Some("."), None, None)).is_err());
        let dynamic = tree(&[(
            "pyproject.toml",
            "[project]\nname = \"d\"\ndynamic = [\"version\"]\n",
        )]);
        let refusal = packages(dynamic.path(), &check(None, None, Some(".")))
            .unwrap_err()
            .to_string();
        assert!(refusal.contains("dynamic"), "{refusal}");
        let missing = tempfile::tempdir().unwrap();
        assert!(packages(missing.path(), &check(Some("."), None, None)).is_err());
    }

    #[test]
    fn the_output_set_must_be_exact() {
        let wanted = vec![
            "d-1.0.0.tar.gz".to_owned(),
            "d-1.0.0-py3-none-any.whl".to_owned(),
        ];
        let good = tree(&[
            ("d-1.0.0.tar.gz", ""),
            ("d-1.0.0-py3-none-any.whl", ""),
            (".gitignore", "*"),
        ]);
        assert!(exact_files(good.path(), &wanted, "uv build").is_ok());
        let native = tree(&[
            ("d-1.0.0.tar.gz", ""),
            ("d-1.0.0-cp312-linux_x86_64.whl", ""),
        ]);
        let refusal = exact_files(native.path(), &wanted, "uv build")
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains("cp312") && refusal.contains("missing"),
            "{refusal}"
        );
        let short = tree(&[("d-1.0.0.tar.gz", "")]);
        assert!(exact_files(short.path(), &wanted, "uv build").is_err());
    }

    #[test]
    fn the_uv_build_requires_hashes_with_the_flag_both_uv_versions_read() {
        let built = uv_build_argv("/made");
        assert!(built.contains(&"--require-hashes".to_owned()), "{built:?}");
        assert!(
            !built.contains(&"--require-build-hashes".to_owned()),
            "{built:?}"
        );
        assert_eq!(
            built,
            argv(&[
                "uv",
                "build",
                "--no-config",
                "--build-constraints",
                BUILD_CONSTRAINTS,
                "--require-hashes",
                "--out-dir",
                "/made",
                ".",
            ])
        );
    }

    #[test]
    fn a_jsr_package_collects_exactly_the_publish_files() {
        // publish.include is a closed set (LICENSE, README.md, src/**/*.ts), publish.exclude
        // drops src/secret.ts, .gitignore drops ignored.txt, node_modules and .git are skipped,
        // and the config itself is force-included though no include names it.
        let dir = tree(&[
            (
                "pkg/jsr.json",
                "{\"name\":\"@scope/demo\",\"version\":\"1.2.0\",\"exports\":\"./mod.ts\",\
                 \"publish\":{\"include\":[\"LICENSE\",\"README.md\",\"src/**/*.ts\"],\
                 \"exclude\":[\"src/secret.ts\"]}}",
            ),
            ("pkg/mod.ts", "export const x: number = 1;\n"),
            ("pkg/LICENSE", "MIT\n"),
            ("pkg/README.md", "# demo\n"),
            ("pkg/src/a.ts", "export const a: number = 1;\n"),
            ("pkg/src/secret.ts", "export const s: number = 2;\n"),
            ("pkg/src/nested/b.ts", "export const b: number = 3;\n"),
            ("pkg/notes.txt", "not included\n"),
            ("pkg/.gitignore", "ignored.txt\n"),
            ("pkg/ignored.txt", "ignored by gitignore\n"),
            ("pkg/node_modules/dep/index.js", "module.exports = 1;\n"),
            ("pkg/.git/config", "[core]\n"),
            ("pkg/.DS_Store", "junk"),
        ]);
        let (file, config) = jsr_config(dir.path(), "pkg").unwrap();
        assert_eq!(file, "pkg/jsr.json");
        let files =
            collect_jsr_files(dir.path(), &dir.path().join("pkg"), &config, "jsr.json").unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(
            rels,
            [
                "LICENSE",
                "README.md",
                "jsr.json",
                "src/a.ts",
                "src/nested/b.ts"
            ]
        );
    }

    #[test]
    fn deno_publish_globs_match_case_insensitively() {
        // deno_config's glob engine runs with case_sensitive: false, for files and plain paths alike.
        assert!(jsr_pattern_matches("src/**/*.TS", "src/deep/a.ts", false));
        assert!(jsr_pattern_matches("SRC/**", "src/a.ts", false));
        assert!(jsr_pattern_matches("ReadMe.md", "README.md", false));
        assert!(!jsr_pattern_matches("src/**/*.ts", "src/deep/a.js", false));
    }

    #[test]
    fn a_vendor_directory_elsewhere_in_the_package_is_collected() {
        // deno skips only the resolved vendor folder (workspace root, vendor = true) and the
        // package-local `vendor` exclude a package config's own vendor = true adds; with neither,
        // a nested vendor/ is an ordinary directory.
        let dir = tree(&[
            (
                "pkg/deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\"}",
            ),
            ("pkg/mod.ts", "export const x: number = 1;\n"),
            ("pkg/sub/vendor/v.ts", "export const v = 1;\n"),
            ("pkg/vendor/top.ts", "export const t = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), "pkg").unwrap();
        let files =
            collect_jsr_files(dir.path(), &dir.path().join("pkg"), &config, "deno.json").unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(
            rels,
            ["deno.json", "mod.ts", "sub/vendor/v.ts", "vendor/top.ts"]
        );
        // The package config's own vendor = true adds the package-local `vendor` exclude, so the
        // top-level vendor/ is excluded (last match wins) but the nested one stays.
        let dir = tree(&[
            (
                "pkg/deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\",\
                 \"vendor\":true}",
            ),
            ("pkg/mod.ts", "export const x: number = 1;\n"),
            ("pkg/sub/vendor/v.ts", "export const v = 1;\n"),
            ("pkg/vendor/top.ts", "export const t = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), "pkg").unwrap();
        let files =
            collect_jsr_files(dir.path(), &dir.path().join("pkg"), &config, "deno.json").unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["deno.json", "mod.ts", "sub/vendor/v.ts"]);
        // A workspace root above the package with vendor = true resolves the vendor folder at the
        // root — outside this package's walk — so the package's own vendor/ is collected unless the
        // package config itself excludes it (here it does not set vendor).
        let dir = tree(&[
            ("deno.json", "{\"workspace\":[\"./pkg\"],\"vendor\":true}"),
            (
                "pkg/deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\"}",
            ),
            ("pkg/mod.ts", "export const x: number = 1;\n"),
            ("pkg/vendor/top.ts", "export const t = 1;\n"),
            ("vendor/root.ts", "export const r = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), "pkg").unwrap();
        let files =
            collect_jsr_files(dir.path(), &dir.path().join("pkg"), &config, "deno.json").unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["deno.json", "mod.ts", "vendor/top.ts"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_jsr_symlink_is_skipped() {
        let dir = tree(&[
            (
                "jsr.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\"}",
            ),
            ("mod.ts", "export const x: number = 1;\n"),
            ("real.ts", "export const r = 1;\n"),
        ]);
        std::os::unix::fs::symlink("real.ts", dir.path().join("link.ts")).unwrap();
        let (_, config) = jsr_config(dir.path(), ".").unwrap();
        let files = collect_jsr_files(dir.path(), dir.path(), &config, "jsr.json").unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["jsr.json", "mod.ts", "real.ts"]);
    }

    #[test]
    fn a_jsr_package_without_publish_include_collects_everything_not_ignored() {
        // No publish.include: the walker reaches the whole package except .gitignore'd files,
        // .git, node_modules, the excluded vendor/ (top-level exclude) and .DS_Store/.gitignore
        // themselves.
        let dir = tree(&[
            (
                "deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\",\
                 \"exclude\":[\"vendor/\"]}",
            ),
            ("mod.ts", "export const x: number = 1;\n"),
            ("data.json", "{}\n"),
            (".gitignore", "secret.txt\n"),
            ("secret.txt", "hidden\n"),
            ("vendor/v.ts", "export const v = 1;\n"),
            ("node_modules/x.js", "1\n"),
        ]);
        let (file, config) = jsr_config(dir.path(), ".").unwrap();
        assert_eq!(file, "deno.json");
        let files = collect_jsr_files(dir.path(), dir.path(), &config, "deno.json").unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["data.json", "deno.json", "mod.ts"]);
    }

    #[test]
    fn a_jsr_tarball_is_reproducible_and_holds_the_expected_entries() {
        let dir = tree(&[
            (
                "jsr.json",
                "{\"name\":\"@scope/demo\",\"version\":\"1.2.0\",\"exports\":\"./mod.ts\"}",
            ),
            ("mod.ts", "export const x: number = 1;\n"),
            ("other.ts", "export const y: number = 2;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), ".").unwrap();
        let files = collect_jsr_files(dir.path(), dir.path(), &config, "jsr.json").unwrap();
        let out1 = tempfile::tempdir().unwrap();
        let one = out1.path().join("one.jsr.tar.gz");
        let two = out1.path().join("two.jsr.tar.gz");
        write_jsr_tarball(&files, 0, &one).unwrap();
        write_jsr_tarball(&files, 0, &two).unwrap();
        let bytes1 = fs::read(&one).unwrap();
        let bytes2 = fs::read(&two).unwrap();
        assert_eq!(bytes1, bytes2, "two packs of the same files differ");
        // The gzip stream is a valid one: `tar -tzf` lists exactly the collected entries.
        let gz = std::process::Command::new("tar")
            .args(["-tzf", one.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            gz.status.success(),
            "tar -tzf failed: {}",
            String::from_utf8_lossy(&gz.stderr)
        );
        let listing = String::from_utf8_lossy(&gz.stdout).into_owned();
        // GNU tar strips a leading ./ when listing; the entries are ./<path> in the archive.
        for name in ["jsr.json", "mod.ts", "other.ts"] {
            assert!(
                listing
                    .lines()
                    .any(|line| line == name || line == format!("./{name}")),
                "{listing}"
            );
        }
    }

    #[test]
    fn a_jsr_version_mismatch_and_a_bad_name_are_refused() {
        let mismatch = tree(&[(
            "jsr.json",
            "{\"name\":\"@scope/demo\",\"version\":\"9.9.9\"}",
        )]);
        let found = packages(mismatch.path(), &check4(None, None, Some("."), None)).unwrap();
        let refusal = agree(&found, "1.2.0").unwrap_err().to_string();
        assert!(refusal.contains("jsr.json says 9.9.9"), "{refusal}");
        for bad in [
            "demo",
            "@scope",
            "@scope/",
            "scope/demo",
            "@scope/a/b",
            "@a..b/x",
        ] {
            let bad_dir = tree(&[(
                "jsr.json",
                &format!("{{\"name\":{bad:?},\"version\":\"1.0.0\"}}"),
            )]);
            let refusal = packages(bad_dir.path(), &check4(None, None, Some("."), None))
                .unwrap_err()
                .to_string();
            assert!(refusal.contains("@scope/name"), "{bad}: {refusal}");
        }
        // deno.jsonc is read (comments stripped) and wins over jsr.json, as discovery resolves it.
        let jsonc = tree(&[
            ("jsr.json", "{\"name\":\"@wrong/x\",\"version\":\"0.0.1\"}"),
            (
                "deno.jsonc",
                "{\n// a comment\n\"name\": \"@s/demo\",\n\"version\": \"1.0.0\",\n}\n",
            ),
        ]);
        let found = packages(jsonc.path(), &check4(None, None, Some("."), None)).unwrap();
        assert_eq!(found[0].name, "@s/demo");
        assert_eq!(found[0].file, "deno.jsonc");
    }

    #[test]
    fn a_jsr_bare_specifier_an_import_map_would_unfurl_is_refused() {
        let dir = tree(&[
            (
                "deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"imports\":{\"@std/path\":\"jsr:@std/path@1\"}}",
            ),
            (
                "mod.ts",
                "import { join } from \"@std/path\";\nexport * from \"./ok.ts\";\nimport x from \"jsr:@std/fs@1\";\n",
            ),
            ("ok.ts", "export const ok: number = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), ".").unwrap();
        let error = collect_jsr_files(dir.path(), dir.path(), &config, "deno.json")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unfurl") && error.contains("@std/path"),
            "{error}"
        );
    }

    #[test]
    fn a_jsr_bare_specifier_a_workspace_roots_import_map_would_unfurl_is_refused() {
        // The member package has no imports of its own; the workspace root's deno.json `imports`
        // (deno resolves a member's bare specifiers through it) still refuses, naming file and specifier.
        let dir = tree(&[
            (
                "deno.json",
                "{\"workspace\":[\"./pkg\"],\"imports\":{\"@std/path\":\"jsr:@std/path@1\"}}",
            ),
            (
                "pkg/deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\"}",
            ),
            (
                "pkg/mod.ts",
                "import { join } from \"@std/path\";\nexport * from \"./ok.ts\";\nimport x from \"jsr:@std/fs@1\";\n",
            ),
            ("pkg/ok.ts", "export const ok: number = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), "pkg").unwrap();
        let error = collect_jsr_files(dir.path(), &dir.path().join("pkg"), &config, "deno.json")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("mod.ts") && error.contains("@std/path"),
            "{error}"
        );
    }

    #[test]
    fn a_jsr_bare_specifier_with_no_resolver_at_all_is_refused() {
        // No config imports and no package.json: deno publish refuses a bare specifier anyway, so the
        // pack refuses earlier, naming file and specifier; relative and URL specifiers stay accepted.
        let dir = tree(&[
            (
                "deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\"}",
            ),
            (
                "mod.ts",
                "import { join } from \"@std/path\";\nexport * from \"./ok.ts\";\nimport x from \"https://example.test/x.ts\";\n",
            ),
            ("ok.ts", "export const ok: number = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), ".").unwrap();
        let error = collect_jsr_files(dir.path(), dir.path(), &config, "deno.json")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("mod.ts") && error.contains("@std/path"),
            "{error}"
        );
        // The same package with only relative, URL and node: specifiers collects normally.
        let dir = tree(&[
            (
                "deno.json",
                "{\"name\":\"@s/demo\",\"version\":\"1.0.0\",\"exports\":\"./mod.ts\"}",
            ),
            (
                "mod.ts",
                "export * from \"./ok.ts\";\nimport x from \"https://example.test/x.ts\";\nimport y from \"node:fs\";\nimport z from \"data:text/javascript,export%20const%20z%20%3D%201\";\n",
            ),
            ("ok.ts", "export const ok: number = 1;\n"),
        ]);
        let (_, config) = jsr_config(dir.path(), ".").unwrap();
        let files = collect_jsr_files(dir.path(), dir.path(), &config, "deno.json").unwrap();
        assert!(files.iter().any(|f| f.rel == "mod.ts"));
    }

    #[test]
    fn both_release_directory_names_are_read_cidr_first() {
        let mut environment = crate::Environment::new();
        let mut set_var = |name: &str, value: &str| set(&mut environment, name, value);
        set_var("CCID_RELEASE_DIR", "/old");
        set_var("CIDR_RELEASE_DIR", "/new");
        set_var("CCID_RELEASE_VERSION", "1.0.0");
        assert_eq!(release_value(&environment, "DIR").as_deref(), Some("/new"));
        assert_eq!(
            release_value(&environment, "VERSION").as_deref(),
            Some("1.0.0")
        );
        environment.remove(&std::ffi::OsString::from("CIDR_RELEASE_DIR"));
        assert_eq!(release_value(&environment, "DIR").as_deref(), Some("/old"));
    }
}
