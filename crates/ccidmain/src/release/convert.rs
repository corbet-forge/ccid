//! `ccid release convert`: `ccid release convert` writes `.ci/release.toml` from `[release]` (F14 step 1).
//!
//! A `[release]` (or `[release.<product>]`) in `.ci/ccid.toml` is the old release flow
//! (`ccid release build|leg|promote`, checks named in the table). `.ci/release.toml` is the
//! new one (the release tool `cidr`, rendered from `[publish]`). This module converts the
//! former into the latter's text, deterministically: one `[[program]]` per release config,
//! each named check kept as a `ccid check --repo . --check <name>` argv.

use super::{Kind, Registry, Releases};
use crate::{failure, Result};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The text of `.ci/release.toml`.
#[derive(Serialize)]
struct ReleaseFile {
    program: Vec<Program>,
}

/// What a platform ships: one own file (as cidr's single form), or a list of own files and pinned upstream bundles.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Artifact {
    One(String),
    Several(Vec<Entry>),
}

/// One file of a platform: an own file name with `{version}`, or `{ upstream = "<name>" [, pin = "<file>"] }`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Entry {
    Own(String),
    Upstream {
        upstream: String,
        /// The pin file each `{key}` of the upstream name is resolved from; absent when the name holds no placeholder.
        #[serde(skip_serializing_if = "Option::is_none")]
        pin: Option<String>,
    },
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One package of a library program (`packages = [{ registry, name, file }]`).
#[derive(Clone, Debug, PartialEq, Serialize)]
struct PackageDecl {
    registry: String,
    name: String,
    file: String,
}

/// The name of a `[release]` registry, as written in `channels`.
fn registry_name(registry: &Registry) -> &'static str {
    match registry {
        Registry::Crates => "crates",
        Registry::Npm => "npm",
        Registry::Pypi => "pypi",
        Registry::Aur => "aur",
        Registry::Jsr => "jsr",
    }
}

/// One `[[program]]` of `.ci/release.toml` (field order as in the target format).
#[derive(Serialize)]
struct Program {
    name: String,
    kind: String,
    /// A single `[release.<product>]`: it keeps the tag `<product>-v<version>` it had.
    #[serde(skip_serializing_if = "is_false")]
    product: bool,
    version: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    platforms: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    supported: Vec<String>,
    build: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    channels: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    packages: Vec<PackageDecl>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    manifests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    scratch: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    receipts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    receipt_identity: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    seal: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    artifacts: BTreeMap<String, Artifact>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    legs: BTreeMap<String, Vec<String>>,
}

/// The file of one observation: a registry directory inside the repository.
fn joined(dir: &str, file: &str) -> String {
    if dir == "." {
        file.to_owned()
    } else {
        format!("{dir}/{file}")
    }
}

fn read_named(root: &Path, relative: &str) -> Result<String> {
    fs::read_to_string(root.join(relative)).map_err(|error| {
        failure(format!(
            "convert cannot read {}: {error}",
            root.join(relative).display()
        ))
    })
}

fn string_at<'a>(table: &'a toml::Value, path: &[&str]) -> Option<&'a str> {
    let mut at = table;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str()
}

/// The JSR package config of a pack `jsr` directory, read as pack.rs reads it (deno.json/deno.jsonc
/// before jsr.json/jsr.jsonc, comments stripped): which file, and its JSON.
fn jsr_config_for_convert(
    repo: &Path,
    dir: &str,
    program_name: &str,
) -> Result<(String, serde_json::Value)> {
    for name in ["deno.json", "deno.jsonc", "jsr.json", "jsr.jsonc"] {
        let file = joined(dir, name);
        let path = repo.join(&file);
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path)
            .map_err(|error| failure(format!("convert cannot read {}: {error}", path.display())))?;
        let stripped = crate::pack::strip_jsonc(&text);
        let json: serde_json::Value = serde_json::from_str(&stripped)
            .map_err(|error| failure(format!("{file} is not JSON: {error}")))?;
        return Ok((file, json));
    }
    Err(failure(format!(
        "[release] {program_name}: the pack check's jsr directory {dir:?} holds no package config (deno.json, deno.jsonc, jsr.json or jsr.jsonc)"
    )))
}

/// The PyPI file-name form of a project name: pack.rs's own rule, so the two never differ.
fn norm_pypi(name: &str) -> String {
    crate::pack::normalised(name)
}

/// The npm tarball stem of a package name (pack.rs: `@scope/name` as `scope-name`).
fn tarball_stem(name: &str) -> String {
    name.trim_start_matches('@').replace('/', "-")
}

/// One packed crate: its name and the directory of its `Cargo.toml`.
struct PackedCrate {
    name: String,
    dir: String,
}

/// The packages of the pack checks of one library, as `packages` tables: crates first (in
/// dependency order), then npm, then jsr, then pypi, each in the order of the checks in `build`.
///
/// pack.rs packs, per pack check, the one crate whose `Cargo.toml` is in its `crates`
/// directory (`cargo package --package <its [package].name>`), so several crates come from
/// several pack checks. A crate that depends by path on another packed crate is published
/// after it.
fn pack_packages(
    repo: &Path,
    packs: &[&crate::Check],
    program_name: &str,
) -> Result<Vec<PackageDecl>> {
    let mut crates: Vec<PackedCrate> = Vec::new();
    let mut others: Vec<PackageDecl> = Vec::new();
    let mut jsr: Vec<PackageDecl> = Vec::new();
    let mut pypi: Vec<PackageDecl> = Vec::new();
    for check in packs {
        for (key, dir) in [
            ("crates", &check.crates),
            ("npm", &check.npm),
            ("jsr", &check.jsr),
            ("pypi", &check.pypi),
        ] {
            if let Some(dir) = dir {
                inside_repo(dir, key, program_name)?;
            }
        }
        if let Some(dir) = &check.crates {
            let manifest_file = joined(dir, "Cargo.toml");
            let text = read_named(repo, &manifest_file)?;
            let table: toml::Value = toml::from_str(&text)
                .map_err(|error| failure(format!("{manifest_file} is not TOML: {error}")))?;
            let name = string_at(&table, &["package", "name"]).ok_or_else(|| {
                failure(format!(
                    "[release] {program_name}: {manifest_file} holds no [package].name (pack.rs packs that one crate)"
                ))
            })?;
            crates.push(PackedCrate {
                name: name.to_owned(),
                dir: dir.clone(),
            });
        }
        if let Some(dir) = &check.npm {
            let file = joined(dir, "package.json");
            let text = read_named(repo, &file)?;
            let json: serde_json::Value = serde_json::from_str(&text)
                .map_err(|error| failure(format!("{file} is not JSON: {error}")))?;
            let name = json.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                failure(format!("[release] {program_name}: {file} holds no name"))
            })?;
            others.push(PackageDecl {
                registry: "npm".to_owned(),
                name: name.to_owned(),
                file: format!("{}-{{version}}.tgz", tarball_stem(name)),
            });
        }
        if let Some(dir) = &check.jsr {
            let (file, json) = jsr_config_for_convert(repo, dir, program_name)?;
            let name = json.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                failure(format!("[release] {program_name}: {file} holds no name"))
            })?;
            if name.split_once('/').is_none_or(|(scope, rest)| {
                !scope.starts_with('@')
                    || scope.len() == 1
                    || rest.is_empty()
                    || rest.contains('/')
                    || name.contains("..")
            }) {
                return Err(failure(format!(
                    "[release] {program_name}: {file} names {name:?}: a JSR package name must be @scope/name"
                )));
            }
            jsr.push(PackageDecl {
                registry: "jsr".to_owned(),
                name: name.to_owned(),
                file: format!(
                    "{}-{{version}}.jsr.tar.gz",
                    crate::pack::jsr_tarball_stem(name)
                ),
            });
        }
        if let Some(dir) = &check.pypi {
            let file = joined(dir, "pyproject.toml");
            let text = read_named(repo, &file)?;
            let table: toml::Value = toml::from_str(&text)
                .map_err(|error| failure(format!("{file} is not TOML: {error}")))?;
            let name = string_at(&table, &["project", "name"]).ok_or_else(|| {
                failure(format!(
                    "[release] {program_name}: {file} holds no [project].name"
                ))
            })?;
            let norm = norm_pypi(name);
            for file in [
                format!("{norm}-{{version}}.tar.gz"),
                format!("{norm}-{{version}}-py3-none-any.whl"),
            ] {
                pypi.push(PackageDecl {
                    registry: "pypi".to_owned(),
                    name: name.to_owned(),
                    file,
                });
            }
        }
    }
    let mut packages: Vec<PackageDecl> = crate_order(repo, &crates)?
        .into_iter()
        .map(|name| PackageDecl {
            registry: "crates".to_owned(),
            file: format!("{name}-{{version}}.crate"),
            name,
        })
        .collect();
    packages.extend(others);
    packages.extend(jsr);
    packages.extend(pypi);
    Ok(packages)
}

/// The packed crates in dependency order: an edge for every path dependency (normal, build or
/// target-specific; dev-dependencies are not published) that points at another packed crate's
/// directory. A crate packed twice is refused.
fn crate_order(repo: &Path, crates: &[PackedCrate]) -> Result<Vec<String>> {
    let canonical = |dir: &Path| fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut by_dir: BTreeMap<std::path::PathBuf, String> = BTreeMap::new();
    let mut nodes: BTreeSet<String> = BTreeSet::new();
    for packed in crates {
        if !nodes.insert(packed.name.clone()) {
            return Err(failure(format!(
                "convert: the crate {} is packed twice",
                packed.name
            )));
        }
        by_dir.insert(canonical(&repo.join(&packed.dir)), packed.name.clone());
    }
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for packed in crates {
        let manifest = read_named(repo, &joined(&packed.dir, "Cargo.toml"))?;
        let table: toml::Value = toml::from_str(&manifest)
            .map_err(|error| failure(format!("{}/Cargo.toml is not TOML: {error}", packed.dir)))?;
        let mut tables: Vec<&toml::Value> = ["dependencies", "build-dependencies"]
            .iter()
            .filter_map(|key| table.get(key))
            .collect();
        if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
            for target in targets.values() {
                tables.extend(
                    ["dependencies", "build-dependencies"]
                        .iter()
                        .filter_map(|key| target.get(key)),
                );
            }
        }
        let base = repo.join(&packed.dir);
        let workspace = workspace_root(repo, &base, &table)?;
        let mut deps = BTreeSet::new();
        for (key, dependency) in tables
            .iter()
            .filter_map(|t| t.as_table())
            .flat_map(|t| t.iter())
        {
            // `key = { workspace = true }` takes its path from the root's [workspace.dependencies], relative to the root.
            let inherited = dependency
                .get("workspace")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            let found = if inherited {
                workspace.as_ref().and_then(|(root, table)| {
                    let path = table
                        .get("workspace")?
                        .get("dependencies")?
                        .get(key)?
                        .get("path")?
                        .as_str()?;
                    Some(root.join(path))
                })
            } else {
                dependency
                    .get("path")
                    .and_then(toml::Value::as_str)
                    .map(|path| base.join(path))
            };
            if let Some(dir) = found {
                if let Some(name) = by_dir.get(&canonical(&dir)) {
                    if *name != packed.name {
                        deps.insert(name.clone());
                    }
                }
            }
        }
        edges.insert(packed.name.clone(), deps);
    }
    topo_sort(&nodes, &edges)
}

/// A pack check's directory stays inside the repository: relative, no `..`, so nothing above the repository is read.
fn inside_repo(dir: &str, key: &str, program_name: &str) -> Result<()> {
    let path = Path::new(dir);
    if path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(failure(format!(
            "[release] {program_name}: the pack check's {key} directory {dir:?} leaves the repository"
        )));
    }
    Ok(())
}

/// The workspace a crate directory belongs to, with its manifest: the directory its `package.workspace` names
/// (relative to the crate, as cargo reads it), else the nearest directory from `dir` up to the repository root
/// whose `Cargo.toml` has a `[workspace]` table. None when there is none inside the repository; a
/// `package.workspace` that leads outside the repository or to no `[workspace]` is refused.
fn workspace_root(
    repo: &Path,
    dir: &Path,
    crate_manifest: &toml::Value,
) -> Result<Option<(std::path::PathBuf, toml::Value)>> {
    let read = |candidate: &Path| -> Result<Option<toml::Value>> {
        let manifest = candidate.join("Cargo.toml");
        if !manifest.is_file() {
            return Ok(None);
        }
        let text = fs::read_to_string(&manifest).map_err(|error| {
            failure(format!(
                "convert cannot read {}: {error}",
                manifest.display()
            ))
        })?;
        toml::from_str(&text)
            .map(Some)
            .map_err(|error| failure(format!("{} is not TOML: {error}", manifest.display())))
    };
    if let Some(named) = string_at(crate_manifest, &["package", "workspace"]) {
        let root = canonical_in(repo, &dir.join(named)).ok_or_else(|| {
            failure(format!(
                "convert: package.workspace = {named:?} in {} leads outside the repository",
                dir.display()
            ))
        })?;
        return match read(&root)? {
            Some(table) if table.get("workspace").is_some() => Ok(Some((root, table))),
            _ => Err(failure(format!(
                "convert: package.workspace = {named:?} in {} names no [workspace] manifest",
                dir.display()
            ))),
        };
    }
    let mut at = Some(dir);
    while let Some(candidate) = at {
        if let Some(table) = read(candidate)? {
            if table.get("workspace").is_some() {
                return Ok(Some((candidate.to_path_buf(), table)));
            }
        }
        if candidate == repo {
            break;
        }
        at = candidate.parent();
    }
    Ok(None)
}

/// `path` resolved, when it lies inside the repository `repo` (both canonical); None otherwise.
fn canonical_in(repo: &Path, path: &Path) -> Option<std::path::PathBuf> {
    let repo = fs::canonicalize(repo).ok()?;
    let path = fs::canonicalize(path).ok()?;
    path.starts_with(&repo).then_some(path)
}

/// Topological order (dependencies first); ties by name. A cycle is refused naming it.
fn topo_sort(
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<String>> {
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut order: Vec<String> = Vec::new();
    let mut remaining: BTreeSet<String> = nodes.clone();
    while !remaining.is_empty() {
        // Ready: every dependency already emitted.
        let ready: Vec<String> = remaining
            .iter()
            .filter(|n| {
                edges
                    .get(*n)
                    .is_none_or(|deps| deps.iter().all(|d| done.contains(d)))
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            let cycle: Vec<&String> = remaining.iter().collect();
            let names: Vec<&str> = cycle.iter().map(|s| s.as_str()).collect();
            return Err(failure(format!(
                "convert: the packed crates form a dependency cycle: {}",
                names.join(", ")
            )));
        }
        // Ties by name: `ready` is already in name order (BTreeSet iteration).
        for name in ready {
            remaining.remove(&name);
            done.insert(name.clone());
            order.push(name);
        }
    }
    Ok(order)
}

/// `["ccid", "check", "--repo", "."]` followed by `"--check", <name>` per named check.
fn check_argv(names: &[String]) -> Vec<String> {
    let mut argv = vec![
        "ccid".to_owned(),
        "check".to_owned(),
        "--repo".to_owned(),
        ".".to_owned(),
    ];
    for name in names {
        argv.push("--check".to_owned());
        argv.push(name.clone());
    }
    argv
}

/// Convert `[release]` into the text of `.ci/release.toml`.
///
/// One `[[program]]` per config in `releases.iter()`, in that order. A config's name is
/// its `product` when set, else `name` (the single `[release]` form needs `--name`).
/// `artifacts` maps a program name to platform → what it ships. `checks` is the manifest's
/// checks, read for a library's pack check; `repo` is where its package files are read.
pub fn convert(
    releases: &Releases,
    name: Option<&str>,
    artifacts: &BTreeMap<String, BTreeMap<String, Artifact>>,
) -> Result<String> {
    convert_in(Path::new("."), releases, name, artifacts, &BTreeMap::new())
}

/// [`convert`] in `repo`, with the manifest's `checks` for the library pack.
pub fn convert_in(
    repo: &Path,
    releases: &Releases,
    name: Option<&str>,
    artifacts: &BTreeMap<String, BTreeMap<String, Artifact>>,
    checks: &BTreeMap<String, crate::Check>,
) -> Result<String> {
    let mut programs = Vec::new();
    let single = releases.iter().count() == 1;
    for config in releases.iter() {
        let program_name = match (&config.product, name) {
            (Some(product), _) => product.clone(),
            (None, Some(name)) => name.to_owned(),
            (None, None) => {
                return Err(failure(
                    "[release] names no product: pass --name <program> for the single form",
                ));
            }
        };
        if config.build.is_empty() {
            return Err(failure(format!(
                "[release] {program_name} names no build check"
            )));
        }
        if config.kind == Kind::Library {
            // One library program, no platforms and no legs. The pack check in `build`
            // names the package directories; `registries` become its channels.
            if !config.platforms.is_empty()
                || !config.supported.is_empty()
                || !config.legs.is_empty()
            {
                let bad = if !config.platforms.is_empty() {
                    "platforms"
                } else if !config.supported.is_empty() {
                    "supported"
                } else {
                    "legs"
                };
                return Err(failure(format!(
                    "[release] {program_name}: kind = \"library\" declares no {bad}"
                )));
            }
            if artifacts.get(&program_name).is_some_and(|m| !m.is_empty()) {
                return Err(failure(format!(
                    "[release] {program_name}: a library takes no --artifact"
                )));
            }
            let channels: Vec<String> = config
                .registries
                .iter()
                .map(registry_name)
                .map(str::to_owned)
                .collect();
            // The pack checks are the named `build` checks that are kind = "pack"; the
            // converter reads their keys (and refuses a registry none of them packs).
            let packs: Vec<&crate::Check> = config
                .build
                .iter()
                .filter_map(|n| checks.get(n).filter(|c| c.kind == crate::pack::KIND))
                .collect();
            if packs.is_empty() {
                return Err(failure(format!(
                    "[release] {program_name}: no pack check in build (a library names its pack check in build)"
                )));
            }
            for registry in &config.registries {
                let key = registry_name(registry);
                let packed = match registry {
                    Registry::Crates => packs.iter().any(|p| p.crates.is_some()),
                    Registry::Npm => packs.iter().any(|p| p.npm.is_some()),
                    Registry::Jsr => packs.iter().any(|p| p.jsr.is_some()),
                    Registry::Pypi => packs.iter().any(|p| p.pypi.is_some()),
                    Registry::Aur => true,
                };
                if !packed {
                    return Err(failure(format!(
                        "[release] {program_name}: registries names {key} but no pack check in build has a {key} key (published, never packed)"
                    )));
                }
            }
            let packages = pack_packages(repo, &packs, &program_name)?;
            programs.push(Program {
                product: single && config.product.is_some(),
                name: program_name,
                kind: "library".to_owned(),
                version: config.version.clone(),
                platforms: Vec::new(),
                supported: Vec::new(),
                build: check_argv(&config.build),
                channels,
                packages,
                manifests: Vec::new(),
                scratch: Vec::new(),
                receipts: Vec::new(),
                receipt_identity: Vec::new(),
                seal: Vec::new(),
                notes: config.notes.clone(),
                artifacts: BTreeMap::new(),
                legs: BTreeMap::new(),
            });
            continue;
        }
        if !config.registries.is_empty() {
            return Err(failure(
                "[release] registries are not converted for a binary (F14 step 3)",
            ));
        }
        // The declared platforms: `platforms`, or `supported` (the tiered form); a config
        // declares one or the other, and both are honoured if both were written.
        let mut declared: Vec<String> = Vec::new();
        for platform in config.platforms.iter().chain(&config.supported) {
            if !declared.contains(platform) {
                declared.push(platform.clone());
            }
        }
        if declared.is_empty() {
            return Err(failure(format!(
                "[release] {program_name} declares no platform (platforms or supported)"
            )));
        }
        let empty = BTreeMap::new();
        let program_artifacts = artifacts.get(&program_name).unwrap_or(&empty);
        for platform in &declared {
            if !program_artifacts.contains_key(platform) {
                return Err(failure(format!(
                    "[release] {program_name}: no artifact for platform {platform} (pass --artifact <platform>=<template>)"
                )));
            }
        }
        for platform in program_artifacts.keys() {
            if !declared.contains(platform) {
                return Err(failure(format!(
                    "[release] {program_name}: artifact for {platform}, which is not a declared platform"
                )));
            }
        }
        let legs = config
            .legs
            .iter()
            .map(|(os, check)| (os.clone(), check_argv(std::slice::from_ref(check))))
            .collect();
        programs.push(Program {
            // Several programs are products in cidr anyway; a single one keeps its product tag only when declared.
            product: single && config.product.is_some(),
            name: program_name,
            kind: "binary".to_owned(),
            version: config.version.clone(),
            platforms: config.platforms.clone(),
            supported: config.supported.clone(),
            build: check_argv(&config.build),
            channels: Vec::new(),
            packages: Vec::new(),
            manifests: config.manifests.clone(),
            scratch: config.scratch.clone(),
            receipts: config.receipts.clone(),
            receipt_identity: config.receipt_identity.clone(),
            // No seal checks, no seal: an argv without a check would run every check of the repository.
            seal: if config.seal.is_empty() {
                Vec::new()
            } else {
                check_argv(&config.seal)
            },
            notes: config.notes.clone(),
            artifacts: program_artifacts.clone(),
            legs,
        });
    }
    let text = toml::to_string(&ReleaseFile { program: programs })?;
    Ok(format!("schema = 1\n\n{text}"))
}

/// Parse `--artifact`, `--upstream` and `--upstream-pin` specs (`[<program>/]<platform>=<name>`; without `<program>/` the spec
/// applies to `name`, the single form's `--name`). A pin spec names the pin file of the upstream spec of the same program
/// and platform (the only one: a platform's upstream bundles each carry at most one pin, and a second one would not say
/// which bundle it belongs to); an upstream name with placeholders needs its pin, an upstream name without one takes none.
/// A platform given once with an own file is the single form; anything more is a list, own files first, in the order given.
/// A name given twice is refused.
fn artifact_map(
    own: &[String],
    upstream: &[String],
    upstream_pin: &[String],
    name: Option<&str>,
) -> Result<BTreeMap<String, BTreeMap<String, Artifact>>> {
    // (program, platform) -> pin path, named keyed by the upstream spec it belongs to.
    let mut pins: BTreeMap<(String, String), String> = BTreeMap::new();
    for spec in upstream_pin {
        let usage = || {
            failure(format!(
                "--upstream-pin {spec:?}: expected [<program>/]<platform>=<path>"
            ))
        };
        let (lhs, pin) = spec.split_once('=').ok_or_else(usage)?;
        let (program, platform) = match lhs.split_once('/') {
            Some((program, platform)) => (program.to_owned(), platform.to_owned()),
            None => {
                let program = name.ok_or_else(|| {
                    failure(format!(
                        "--upstream-pin {spec:?} names no program and --name is not given"
                    ))
                })?;
                (program.to_owned(), lhs.to_owned())
            }
        };
        if program.is_empty() || platform.is_empty() || pin.is_empty() {
            return Err(usage());
        }
        let pin_path = std::path::Path::new(pin);
        if pin_path.is_absolute()
            || pin_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(failure(format!(
                "--upstream-pin {spec:?}: pin {pin:?} must be a relative path inside the repository (no absolute path, no ..)"
            )));
        }
        if pins
            .insert((program.clone(), platform.clone()), pin.to_owned())
            .is_some()
        {
            return Err(failure(format!(
                "--upstream-pin {spec:?}: {program}/{platform} is given a pin twice"
            )));
        }
    }
    let mut entries: BTreeMap<String, BTreeMap<String, Vec<Entry>>> = BTreeMap::new();
    let specs = own
        .iter()
        .map(|spec| ("--artifact", spec, false))
        .chain(upstream.iter().map(|spec| ("--upstream", spec, true)));
    let mut names: Vec<(String, String)> = Vec::new();
    for (flag, spec, is_upstream) in specs {
        let usage = || {
            failure(format!(
                "{flag} {spec:?}: expected [<program>/]<platform>=<name>"
            ))
        };
        let (lhs, file) = spec.split_once('=').ok_or_else(usage)?;
        let (program, platform) = match lhs.split_once('/') {
            Some((program, platform)) => (program.to_owned(), platform.to_owned()),
            None => {
                let program = name.ok_or_else(|| {
                    failure(format!(
                        "{flag} {spec:?} names no program and --name is not given"
                    ))
                })?;
                (program.to_owned(), lhs.to_owned())
            }
        };
        if program.is_empty() || platform.is_empty() || file.is_empty() {
            return Err(usage());
        }
        // An upstream entry carries its pin when one is named for its program and platform (at most one bundle of a
        // platform carries a pin); an own-file spec never takes it, and a second placeholder name of the platform is
        // refused by the one-pin rule before the missing-pin one.
        let pinned = is_upstream
            && entries.get(&program).is_some_and(|platforms| {
                platforms.get(&platform).is_some_and(|list| {
                    list.iter()
                        .any(|e| matches!(e, Entry::Upstream { pin: Some(_), .. }))
                })
            });
        if pinned && file.contains('{') {
            return Err(failure(format!(
                "--upstream {spec:?}: {program}/{platform} already carries a pinned upstream bundle; one pin per platform"
            )));
        }
        let pin = if is_upstream {
            pins.remove(&(program.clone(), platform.clone()))
        } else {
            None
        };
        if is_upstream && file.contains('{') && pin.is_none() {
            return Err(failure(format!(
                "--upstream {spec:?}: an upstream name with placeholders needs --upstream-pin <platform>=<path> (each {{key}} is resolved from the pin file)"
            )));
        }
        if is_upstream && !file.contains('{') && pin.is_some() {
            return Err(failure(format!(
                "--upstream {spec:?}: no placeholder in the name for the pin {pin:?} to fill; the pin is written only for a name that holds one"
            )));
        }
        if !is_upstream && !file.contains("{version}") {
            return Err(failure(format!(
                "--artifact {spec:?}: an own file carries the released version as {{version}} (a pinned upstream bundle is --upstream)"
            )));
        }
        let key = (program.clone(), file.to_owned());
        if names.contains(&key) {
            return Err(failure(format!(
                "{program}: the file {file:?} is given twice"
            )));
        }
        names.push(key);
        let entry = if is_upstream {
            Entry::Upstream {
                upstream: file.to_owned(),
                pin,
            }
        } else {
            Entry::Own(file.to_owned())
        };
        entries
            .entry(program)
            .or_default()
            .entry(platform)
            .or_default()
            .push(entry);
    }
    if let Some(((program, platform), pin)) = pins.into_iter().next() {
        return Err(failure(format!(
            "--upstream-pin {program}/{platform}={pin:?}: no --upstream names a bundle for {platform} (the pin belongs to an upstream spec)"
        )));
    }
    Ok(entries
        .into_iter()
        .map(|(program, platforms)| {
            let platforms = platforms
                .into_iter()
                .map(|(platform, mut list)| {
                    let artifact = match list.as_slice() {
                        [Entry::Own(file)] => Artifact::One(file.clone()),
                        _ => Artifact::Several(std::mem::take(&mut list)),
                    };
                    (platform, artifact)
                })
                .collect();
            (program, platforms)
        })
        .collect())
}

/// `ccid release convert`: print `.ci/release.toml` for the repository, or write it with
/// `--write` (refusing a file that already exists). `.ci/ccid.toml` is never edited.
pub fn run(
    repo: &Path,
    name: Option<&str>,
    artifact_specs: &[String],
    upstream_specs: &[String],
    upstream_pin_specs: &[String],
    write: bool,
) -> Result<ExitCode> {
    let (manifest, _) = crate::load_manifest(repo, Path::new(".ci/ccid.toml"))?;
    let releases = manifest
        .release
        .as_ref()
        .ok_or_else(|| failure(".ci/ccid.toml declares no [release] to convert"))?;
    let artifacts = artifact_map(artifact_specs, upstream_specs, upstream_pin_specs, name)?;
    let text = convert_in(repo, releases, name, &artifacts, &manifest.checks)?;
    if write {
        let path: PathBuf = repo.join(".ci/release.toml");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    failure(format!("{} already exists", path.display()))
                } else {
                    failure(format!("cannot write {}: {error}", path.display()))
                }
            })?;
        file.write_all(text.as_bytes())
            .map_err(|error| failure(format!("cannot write {}: {error}", path.display())))?;
    } else {
        print!("{text}");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn releases(text: &str) -> Releases {
        toml::from_str(text).unwrap()
    }

    fn artifacts(
        entries: &[(&str, &[(&str, &str)])],
    ) -> BTreeMap<String, BTreeMap<String, Artifact>> {
        entries
            .iter()
            .map(|(program, map)| {
                (
                    (*program).to_owned(),
                    map.iter()
                        .map(|(platform, template)| {
                            (
                                (*platform).to_owned(),
                                Artifact::One((*template).to_owned()),
                            )
                        })
                        .collect(),
                )
            })
            .collect()
    }

    const SINGLE: &str = "kind = \"binary\"\n\
        version = \"Cargo.toml\"\n\
        platforms = [\"linux-x86_64\", \"windows-x86_64\"]\n\
        build = [\"release-build\"]\n\
        legs = { windows = \"windows-leg\" }\n\
        seal = [\"seal-a\", \"seal-b\"]\n\
        manifests = [\"manifest.json\"]\n\
        scratch = [\"macos-tests-*\"]\n\
        receipts = [\"*.receipt.json\"]\n\
        receipt_identity = [\"source\", \"sha256\"]\n\
        notes = \"CHANGELOG.md\"\n";

    fn single_artifacts() -> BTreeMap<String, BTreeMap<String, Artifact>> {
        artifacts(&[(
            "prog",
            &[
                ("linux-x86_64", "prog-v{version}-linux-x86_64"),
                ("windows-x86_64", "prog-v{version}-windows-x86_64.exe"),
            ],
        )])
    }

    #[test]
    fn the_single_form_converts_to_the_golden_text() {
        let text = convert(&releases(SINGLE), Some("prog"), &single_artifacts()).unwrap();
        assert_eq!(
            text,
            "schema = 1\n\
             \n\
             [[program]]\n\
             name = \"prog\"\n\
             kind = \"binary\"\n\
             version = \"Cargo.toml\"\n\
             platforms = [\"linux-x86_64\", \"windows-x86_64\"]\n\
             build = [\"ccid\", \"check\", \"--repo\", \".\", \"--check\", \"release-build\"]\n\
             manifests = [\"manifest.json\"]\n\
             scratch = [\"macos-tests-*\"]\n\
             receipts = [\"*.receipt.json\"]\n\
             receipt_identity = [\"source\", \"sha256\"]\n\
             seal = [\"ccid\", \"check\", \"--repo\", \".\", \"--check\", \"seal-a\", \"--check\", \"seal-b\"]\n\
             notes = \"CHANGELOG.md\"\n\
             \n\
             [program.artifacts]\n\
             linux-x86_64 = \"prog-v{version}-linux-x86_64\"\n\
             windows-x86_64 = \"prog-v{version}-windows-x86_64.exe\"\n\
             \n\
             [program.legs]\n\
             windows = [\"ccid\", \"check\", \"--repo\", \".\", \"--check\", \"windows-leg\"]\n"
        );
    }

    #[test]
    fn the_product_form_converts_each_product_in_order() {
        let text = releases(
            "[cli]\n\
             kind = \"binary\"\n\
             version = \"cli/Cargo.toml\"\n\
             platforms = [\"linux-x86_64\"]\n\
             build = [\"cli-build\"]\n\
             \n\
             [tui]\n\
             kind = \"binary\"\n\
             version = \"tui/Cargo.toml\"\n\
             supported = [\"linux-x64\", \"windows-x64\"]\n\
             build = [\"tui-build\"]\n\
             legs = { windows = \"tui-windows\" }\n",
        );
        let map = artifacts(&[
            ("cli", &[("linux-x86_64", "cli-v{version}-linux-x86_64")]),
            (
                "tui",
                &[
                    ("linux-x64", "tui-v{version}-linux-x64"),
                    ("windows-x64", "tui-v{version}-windows-x64.exe"),
                ],
            ),
        ]);
        let converted = convert(&text, None, &map).unwrap();
        let cli = converted.find("name = \"cli\"").unwrap();
        let tui = converted.find("name = \"tui\"").unwrap();
        assert!(cli < tui, "{converted}");
        assert!(
            !converted.contains("seal"),
            "no seal checks, no seal: {converted}"
        );
        assert_eq!(converted.matches("[[program]]").count(), 2, "{converted}");
        assert!(converted.contains("supported = [\"linux-x64\", \"windows-x64\"]"));
        assert!(converted.contains("linux-x64 = \"tui-v{version}-linux-x64\""));
        assert!(converted.contains(
            "windows = [\"ccid\", \"check\", \"--repo\", \".\", \"--check\", \"tui-windows\"]"
        ));
    }

    #[test]
    fn registries_are_refused_for_a_binary() {
        let text = format!("{SINGLE}registries = [\"crates\"]\n");
        let error = convert(&releases(&text), Some("prog"), &single_artifacts())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("registries are not converted for a binary"),
            "{error}"
        );
    }

    fn library_repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        dir
    }

    fn pack_check(crates: Option<&str>, npm: Option<&str>, pypi: Option<&str>) -> crate::Check {
        pack_check4(crates, npm, None, pypi)
    }

    fn pack_check4(
        crates: Option<&str>,
        npm: Option<&str>,
        jsr: Option<&str>,
        pypi: Option<&str>,
    ) -> crate::Check {
        crate::Check {
            kind: crate::pack::KIND.into(),
            crates: crates.map(str::to_owned),
            npm: npm.map(str::to_owned),
            jsr: jsr.map(str::to_owned),
            pypi: pypi.map(str::to_owned),
            ..crate::Check::default()
        }
    }

    fn library_convert(
        repo: &Path,
        release: &str,
        checks: &BTreeMap<String, crate::Check>,
    ) -> Result<String> {
        convert_in(
            repo,
            &releases(release),
            Some("prog"),
            &BTreeMap::new(),
            checks,
        )
    }

    #[test]
    fn a_crates_only_library_converts() {
        let repo = library_repo(&[(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"1.2.0\"\n",
        )]);
        let checks = BTreeMap::from([("pack".to_owned(), pack_check(Some("."), None, None))]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\"]\n",
            &checks,
        )
        .unwrap();
        assert!(text.contains("kind = \"library\""), "{text}");
        assert!(text.contains("channels = [\"crates\"]"), "{text}");
        assert!(text.contains("registry = \"crates\""), "{text}");
        assert!(text.contains("name = \"demo\""), "{text}");
        assert!(text.contains("file = \"demo-{version}.crate\""), "{text}");
        assert!(
            text.contains(
                "build = [\"ccid\", \"check\", \"--repo\", \".\", \"--check\", \"pack\"]"
            ),
            "{text}"
        );
    }

    #[test]
    fn an_npm_only_library_converts_and_a_scoped_name_drops_the_at() {
        let repo = library_repo(&[(
            "js/package.json",
            "{\"name\":\"@scope/demo\",\"version\":\"1.2.0\"}",
        )]);
        let checks = BTreeMap::from([("pack".to_owned(), pack_check(None, Some("js"), None))]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"package.json\"\nbuild = [\"pack\"]\nregistries = [\"npm\"]\n",
            &checks,
        )
        .unwrap();
        assert!(text.contains("registry = \"npm\""), "{text}");
        assert!(text.contains("name = \"@scope/demo\""), "{text}");
        assert!(
            text.contains("file = \"scope-demo-{version}.tgz\""),
            "{text}"
        );
    }

    #[test]
    fn a_pypi_only_library_converts_with_its_two_files() {
        let repo = library_repo(&[(
            "py/pyproject.toml",
            "[project]\nname = \"My.Package-Name\"\nversion = \"1.2.0\"\n",
        )]);
        let checks = BTreeMap::from([("pack".to_owned(), pack_check(None, None, Some("py")))]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"py/pyproject.toml\"\nbuild = [\"pack\"]\nregistries = [\"pypi\"]\n",
            &checks,
        )
        .unwrap();
        assert!(text.contains("registry = \"pypi\""), "{text}");
        assert!(text.contains("name = \"My.Package-Name\""), "{text}");
        assert!(
            text.contains("file = \"my_package_name-{version}.tar.gz\""),
            "{text}"
        );
        assert!(
            text.contains("file = \"my_package_name-{version}-py3-none-any.whl\""),
            "{text}"
        );
    }

    #[test]
    fn cgreet_shape_is_one_library_program() {
        let repo = library_repo(&[
            (
                "Cargo.toml",
                "[package]\nname = \"cgreet\"\nversion = \"0.3.0\"\n",
            ),
            (
                "js/@corbet-labs/cgreet/package.json",
                "{\"name\":\"@corbet-labs/cgreet\",\"version\":\"0.3.0\"}",
            ),
            (
                "js/@corbet-labs/cgreet/jsr.json",
                "{\"name\":\"@corbet-labs/cgreet\",\"version\":\"0.3.0\"}",
            ),
            (
                "py/pyproject.toml",
                "[project]\nname = \"cgreet\"\nversion = \"0.3.0\"\n",
            ),
        ]);
        let checks = BTreeMap::from([(
            "pack".to_owned(),
            pack_check4(
                Some("."),
                Some("js/@corbet-labs/cgreet"),
                Some("js/@corbet-labs/cgreet"),
                Some("py"),
            ),
        )]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\", \"npm\", \"jsr\", \"pypi\"]\n",
            &checks,
        )
        .unwrap();
        assert_eq!(text.matches("[[program]]").count(), 1, "{text}");
        assert!(
            text.contains("channels = [\"crates\", \"npm\", \"jsr\", \"pypi\"]"),
            "{text}"
        );
        assert!(text.contains("file = \"cgreet-{version}.crate\""), "{text}");
        assert!(
            text.contains("file = \"corbet-labs-cgreet-{version}.tgz\""),
            "{text}"
        );
        assert!(
            text.contains("file = \"corbet-labs-cgreet-{version}.jsr.tar.gz\""),
            "{text}"
        );
        assert!(
            text.contains("file = \"cgreet-{version}.tar.gz\""),
            "{text}"
        );
        // Crates first, then npm, then jsr, then pypi.
        let crates_at = text.find("cgreet-{version}.crate").unwrap();
        let npm_at = text.find("corbet-labs-cgreet-{version}.tgz").unwrap();
        let jsr_at = text
            .find("corbet-labs-cgreet-{version}.jsr.tar.gz")
            .unwrap();
        let pypi_at = text.find("cgreet-{version}.tar.gz").unwrap();
        assert!(
            crates_at < npm_at && npm_at < jsr_at && jsr_at < pypi_at,
            "{text}"
        );
    }

    #[test]
    fn a_jsr_only_library_converts_with_its_tarball() {
        let repo = library_repo(&[(
            "jsr.json",
            "{\"name\":\"@scope/demo\",\"version\":\"1.2.0\"}",
        )]);
        let checks =
            BTreeMap::from([("pack".to_owned(), pack_check4(None, None, Some("."), None))]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"jsr.json\"\nbuild = [\"pack\"]\nregistries = [\"jsr\"]\n",
            &checks,
        )
        .unwrap();
        assert!(text.contains("registry = \"jsr\""), "{text}");
        assert!(text.contains("name = \"@scope/demo\""), "{text}");
        assert!(
            text.contains("file = \"scope-demo-{version}.jsr.tar.gz\""),
            "{text}"
        );
        // deno.json (here .jsonc) is read too, comments and all.
        let repo = library_repo(&[(
            "deno.jsonc",
            "{\n// comment\n\"name\": \"@s/demo\",\n\"version\": \"1.2.0\",\n}\n",
        )]);
        let checks =
            BTreeMap::from([("pack".to_owned(), pack_check4(None, None, Some("."), None))]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"deno.jsonc\"\nbuild = [\"pack\"]\nregistries = [\"jsr\"]\n",
            &checks,
        )
        .unwrap();
        assert!(
            text.contains("file = \"s-demo-{version}.jsr.tar.gz\""),
            "{text}"
        );
    }

    #[test]
    fn a_jsr_registry_without_a_pack_key_is_refused_naming_the_key() {
        let repo = library_repo(&[(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"1.2.0\"\n",
        )]);
        let checks = BTreeMap::from([("pack".to_owned(), pack_check(Some("."), None, None))]);
        let error = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\", \"jsr\"]\n",
            &checks,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("jsr") && error.contains("no pack check in build has a jsr key"),
            "{error}"
        );
    }

    #[test]
    fn a_library_registry_without_a_pack_key_is_refused() {
        let repo = library_repo(&[(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"1.2.0\"\n",
        )]);
        let checks = BTreeMap::from([("pack".to_owned(), pack_check(Some("."), None, None))]);
        let error = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\", \"npm\"]\n",
            &checks,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("npm") && error.contains("never packed"),
            "{error}"
        );
    }

    #[test]
    fn the_pypi_name_is_pep503_normalised() {
        assert_eq!(norm_pypi("My.Package-Name"), "my_package_name");
        // A run of separators is one `_`, as PEP 503 and the wheel name have it.
        assert_eq!(norm_pypi("a--b.c"), "a_b_c");
        assert_eq!(norm_pypi("A_-_B"), "a_b");
    }

    #[test]
    fn packed_crates_come_in_dependency_order() {
        // `a` depends on `z` by path: name order would put `a` first, the build order names `a`
        // first too, and still `z` is published first. `m` is unrelated and keeps its name place.
        let repo = library_repo(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/a\", \"crates/m\", \"crates/z\"]\nresolver = \"2\"\n",
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\
                 [dependencies]\nz = { path = \"../z\", version = \"1.0.0\" }\n",
            ),
            (
                "crates/m/Cargo.toml",
                "[package]\nname = \"m\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\
                 [dev-dependencies]\na = { path = \"../a\" }\n",
            ),
            (
                "crates/z/Cargo.toml",
                "[package]\nname = \"z\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
            ),
        ]);
        let checks = BTreeMap::from([
            (
                "pack-a".to_owned(),
                pack_check(Some("crates/a"), None, None),
            ),
            (
                "pack-m".to_owned(),
                pack_check(Some("crates/m"), None, None),
            ),
            (
                "pack-z".to_owned(),
                pack_check(Some("crates/z"), None, None),
            ),
        ]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack-a\", \"pack-m\", \"pack-z\"]\nregistries = [\"crates\"]\n",
            &checks,
        )
        .unwrap();
        let at = |name: &str| text.find(&format!("\"{name}-{{version}}.crate\"")).unwrap();
        assert!(at("m") < at("z") && at("z") < at("a"), "m, z, a: {text}");
    }

    #[test]
    fn a_dependency_inherited_from_the_workspace_orders_the_crates() {
        // `a` inherits `z` from [workspace.dependencies]: its path is relative to the root, not to `a`.
        let repo = library_repo(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/a\", \"crates/z\"]\n\
                 [workspace.dependencies]\nz = { path = \"crates/z\", version = \"1.0.0\" }\n",
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"1.0.0\"\n[dependencies]\nz = { workspace = true }\n",
            ),
            (
                "crates/z/Cargo.toml",
                "[package]\nname = \"z\"\nversion = \"1.0.0\"\n",
            ),
        ]);
        let checks = BTreeMap::from([
            (
                "pack-a".to_owned(),
                pack_check(Some("crates/a"), None, None),
            ),
            (
                "pack-z".to_owned(),
                pack_check(Some("crates/z"), None, None),
            ),
        ]);
        let text = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack-a\", \"pack-z\"]\nregistries = [\"crates\"]\n",
            &checks,
        )
        .unwrap();
        let at = |name: &str| text.find(&format!("\"{name}-{{version}}.crate\"")).unwrap();
        assert!(at("z") < at("a"), "z before a: {text}");
    }

    #[test]
    fn an_explicit_package_workspace_is_the_root_inherited_paths_come_from() {
        // The nearest [workspace] (the repository root) names no `z`; the one `a`'s package.workspace names does.
        let repo = library_repo(&[
            ("Cargo.toml", "[workspace]\nmembers = []\n"),
            (
                "tools/ws/Cargo.toml",
                "[workspace]\nmembers = [\"../../libs/a\", \"../../libs/z\"]\n\
                 [workspace.dependencies]\nz = { path = \"../../libs/z\" }\n",
            ),
            (
                "libs/a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"1.0.0\"\nworkspace = \"../../tools/ws\"\n\
                 [dependencies]\nz = { workspace = true }\n",
            ),
            (
                "libs/z/Cargo.toml",
                "[package]\nname = \"z\"\nversion = \"1.0.0\"\nworkspace = \"../../tools/ws\"\n",
            ),
        ]);
        let checks = BTreeMap::from([
            ("pack-a".to_owned(), pack_check(Some("libs/a"), None, None)),
            ("pack-z".to_owned(), pack_check(Some("libs/z"), None, None)),
        ]);
        let release = "kind = \"library\"\nversion = \"libs/a/Cargo.toml\"\nbuild = [\"pack-a\", \"pack-z\"]\nregistries = [\"crates\"]\n";
        let text = library_convert(repo.path(), release, &checks).unwrap();
        let at = |name: &str| text.find(&format!("\"{name}-{{version}}.crate\"")).unwrap();
        assert!(at("z") < at("a"), "z before a: {text}");
    }

    #[test]
    fn a_pack_directory_that_leaves_the_repository_is_refused() {
        let repo = library_repo(&[(
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n",
        )]);
        for dir in ["../a", "a/../../x", "/etc"] {
            let checks = BTreeMap::from([("pack".to_owned(), pack_check(Some(dir), None, None))]);
            let error = library_convert(
                repo.path(),
                "kind = \"library\"\nversion = \"a/Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\"]\n",
                &checks,
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("leaves the repository"), "{dir}: {error}");
        }
    }

    #[test]
    fn a_crate_cycle_between_pack_checks_is_refused_naming_it() {
        let repo = library_repo(&[
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"1.0.0\"\n[dependencies]\nb = { path = \"../b\" }\n",
            ),
            (
                "b/Cargo.toml",
                "[package]\nname = \"b\"\nversion = \"1.0.0\"\n[build-dependencies]\na = { path = \"../a\" }\n",
            ),
        ]);
        let checks = BTreeMap::from([
            ("pack-a".to_owned(), pack_check(Some("a"), None, None)),
            ("pack-b".to_owned(), pack_check(Some("b"), None, None)),
        ]);
        let error = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"a/Cargo.toml\"\nbuild = [\"pack-a\", \"pack-b\"]\nregistries = [\"crates\"]\n",
            &checks,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("cycle: a, b"), "{error}");
    }

    #[test]
    fn a_workspace_root_without_a_package_is_refused_as_pack_rs_refuses_it() {
        let repo = library_repo(&[("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n")]);
        let checks = BTreeMap::from([("pack".to_owned(), pack_check(Some("."), None, None))]);
        let error = library_convert(
            repo.path(),
            "kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\nregistries = [\"crates\"]\n",
            &checks,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("holds no [package].name"), "{error}");
    }

    #[test]
    fn a_crate_cycle_is_refused_naming_it() {
        let nodes: BTreeSet<String> = ["a".to_owned(), "b".to_owned()].into_iter().collect();
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("a".to_owned(), BTreeSet::from(["b".to_owned()]));
        edges.insert("b".to_owned(), BTreeSet::from(["a".to_owned()]));
        let error = topo_sort(&nodes, &edges).unwrap_err().to_string();
        assert!(
            error.contains("cycle") && error.contains('a') && error.contains('b'),
            "{error}"
        );
    }

    #[test]
    fn a_missing_artifact_is_refused() {
        let map = artifacts(&[("prog", &[("linux-x86_64", "prog-v{version}-linux-x86_64")])]);
        let error = convert(&releases(SINGLE), Some("prog"), &map)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no artifact for platform windows-x86_64"),
            "{error}"
        );
    }

    #[test]
    fn an_artifact_for_an_undeclared_platform_is_refused() {
        let mut map = single_artifacts();
        map.get_mut("prog").unwrap().insert(
            "macos-arm64".to_owned(),
            Artifact::One("prog-v{version}-macos-arm64".to_owned()),
        );
        let error = convert(&releases(SINGLE), Some("prog"), &map)
            .unwrap_err()
            .to_string();
        assert!(error.contains("macos-arm64"), "{error}");
        assert!(error.contains("not a declared platform"), "{error}");
    }

    #[test]
    fn several_files_of_a_platform_become_a_list_and_a_name_twice_is_refused() {
        let own = [
            "linux-x86_64=cimx-v{version}-musl".to_owned(),
            "linux-x86_64=immich-mount-v{version}-musl".to_owned(),
        ];
        let upstream = ["linux-x86_64=seaweedfs-cw-4.51-cw2-linux-amd64.tar.gz".to_owned()];
        let map = artifact_map(&own, &upstream, &[], Some("prog")).unwrap();
        assert_eq!(
            map["prog"]["linux-x86_64"],
            Artifact::Several(vec![
                Entry::Own("cimx-v{version}-musl".to_owned()),
                Entry::Own("immich-mount-v{version}-musl".to_owned()),
                Entry::Upstream {
                    upstream: "seaweedfs-cw-4.51-cw2-linux-amd64.tar.gz".to_owned(),
                    pin: None,
                },
            ])
        );
        // One own file stays the single form.
        let map = artifact_map(&own[..1], &[], &[], Some("prog")).unwrap();
        assert_eq!(
            map["prog"]["linux-x86_64"],
            Artifact::One("cimx-v{version}-musl".to_owned())
        );
        // A name given twice, an own file without {version}, an upstream name with a placeholder and no pin: refused.
        let twice = [own[0].clone(), own[0].clone()];
        let error = artifact_map(&twice, &[], &[], Some("prog"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("given twice"), "{error}");
        let error = artifact_map(
            &["linux-x86_64=cv-linux".to_owned()],
            &[],
            &[],
            Some("prog"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("{version}") && error.contains("--upstream"),
            "{error}"
        );
        let error = artifact_map(
            &[],
            &["linux-x86_64=x-{version}".to_owned()],
            &[],
            Some("prog"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("--upstream-pin") && error.contains("needs"),
            "{error}"
        );
        // Two programs may share a platform name.
        let specs = [
            "cli/linux-x86_64=a-v{version}".to_owned(),
            "tui/linux-x86_64=b-v{version}".to_owned(),
        ];
        assert_eq!(artifact_map(&specs, &[], &[], None).unwrap().len(), 2);
    }

    #[test]
    fn a_list_is_written_as_cidr_reads_it() {
        let own = [
            "linux-x86_64=cimx-v{version}-musl".to_owned(),
            "linux-x86_64=immich-mount-v{version}-musl".to_owned(),
        ];
        let upstream = ["linux-x86_64=bundle-1.0.tar.gz".to_owned()];
        let text = "kind = \"binary\"\n\
            version = \"Cargo.toml\"\n\
            platforms = [\"linux-x86_64\"]\n\
            build = [\"b\"]\n";
        let map = artifact_map(&own, &upstream, &[], Some("prog")).unwrap();
        let converted = convert(&releases(text), Some("prog"), &map).unwrap();
        let parsed: toml::Table = toml::from_str(&converted).unwrap();
        let list = parsed["program"][0]["artifacts"]["linux-x86_64"]
            .as_array()
            .unwrap();
        assert_eq!(list[0].as_str(), Some("cimx-v{version}-musl"));
        assert_eq!(
            list[2]["upstream"].as_str(),
            Some("bundle-1.0.tar.gz"),
            "{converted}"
        );
        assert!(
            list[2].get("pin").is_none(),
            "no pin was named: {converted}"
        );
    }

    #[test]
    fn an_upstream_pin_is_written_with_its_upstream_name() {
        let upstream =
            ["linux-x86_64=seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz".to_owned()];
        let pins = ["linux-x86_64=patches/seaweedfs.pin".to_owned()];
        let map = artifact_map(&[], &upstream, &pins, Some("prog")).unwrap();
        assert_eq!(
            map["prog"]["linux-x86_64"],
            Artifact::Several(vec![Entry::Upstream {
                upstream: "seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz".to_owned(),
                pin: Some("patches/seaweedfs.pin".to_owned()),
            }])
        );
        let text = "kind = \"binary\"\n\
            version = \"Cargo.toml\"\n\
            platforms = [\"linux-x86_64\"]\n\
            build = [\"b\"]\n";
        let converted = convert(&releases(text), Some("prog"), &map).unwrap();
        let parsed: toml::Table = toml::from_str(&converted).unwrap();
        let item = &parsed["program"][0]["artifacts"]["linux-x86_64"]
            .as_array()
            .unwrap()[0];
        assert_eq!(
            item["upstream"].as_str(),
            Some("seaweedfs-cw-{version}-{patch_level}-linux-amd64.tar.gz"),
            "{converted}"
        );
        assert_eq!(
            item["pin"].as_str(),
            Some("patches/seaweedfs.pin"),
            "{converted}"
        );
        // A pin for a name without placeholders, a pin with no upstream, a pin given twice, a pin twice for the
        // same platform, an absolute pin and a pin with .. : refused, naming the flag and the spec.
        let error = artifact_map(
            &[],
            &["linux-x86_64=bundle-1.0.tgz".to_owned()],
            &pins,
            Some("prog"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("no placeholder"), "{error}");
        let error = artifact_map(&[], &[], &pins, Some("prog"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--upstream-pin") && error.contains("no --upstream"),
            "{error}"
        );
        let error = artifact_map(
            &[],
            &upstream,
            &[pins[0].clone(), pins[0].clone()],
            Some("prog"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("given a pin twice"), "{error}");
        for bad in ["/etc/x.pin", "../x.pin", "patches/../x.pin"] {
            let error = artifact_map(
                &[],
                &upstream,
                &[format!("linux-x86_64={bad}")],
                Some("prog"),
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains(bad), "{bad}: {error}");
        }
        // Two pinned bundles of one platform would need two pins: the second is refused.
        let two = [
            "linux-x86_64=a-{version}.tgz".to_owned(),
            "linux-x86_64=b-{version}.tgz".to_owned(),
        ];
        let error = artifact_map(&[], &two, &pins, Some("prog"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("one pin per platform"), "{error}");
    }

    /// cbkp, cnfr and csec released as `[release.<product>]` alone, tagged `<product>-v<version>`: the converted program
    /// declares `product = true` so the tag stays; the single `[release]` form and several products do not.
    #[test]
    fn a_single_product_declares_itself_a_product() {
        for (product, file) in [
            ("cbkp", "cbkp-v{version}-x86_64-unknown-linux-musl"),
            ("cnfr", "infra-v{version}-x86_64-unknown-linux-musl"),
            ("csec", "vars-v{version}-x86_64-unknown-linux-musl"),
        ] {
            let text = format!(
                "[{product}]\nkind = \"binary\"\nversion = \"{product}/Cargo.toml\"\n\
                 platforms = [\"linux-x86_64\"]\nbuild = [\"{product}-release-build\"]\n"
            );
            let map = artifacts(&[(product, &[("linux-x86_64", file)])]);
            let converted = convert(&releases(&text), None, &map).unwrap();
            assert!(
                converted.contains(&format!(
                    "name = \"{product}\"\nkind = \"binary\"\nproduct = true\n"
                )),
                "{converted}"
            );
        }
        let text = convert(&releases(SINGLE), Some("prog"), &single_artifacts()).unwrap();
        assert!(!text.contains("product"), "{text}");
    }

    #[test]
    fn the_single_form_without_a_name_is_refused() {
        let error = convert(&releases(SINGLE), None, &single_artifacts())
            .unwrap_err()
            .to_string();
        assert!(error.contains("--name"), "{error}");
    }

    #[test]
    fn the_same_input_converts_to_identical_bytes() {
        let first = convert(&releases(SINGLE), Some("prog"), &single_artifacts()).unwrap();
        let second = convert(&releases(SINGLE), Some("prog"), &single_artifacts()).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn artifact_specs_parse_with_and_without_a_program() {
        let specs: Vec<String> = [
            "linux-x86_64=prog-v{version}-linux-x86_64".to_owned(),
            "tui/linux-x64=tui-v{version}-linux-x64".to_owned(),
        ]
        .to_vec();
        let map = artifact_map(&specs, &[], &[], Some("prog")).unwrap();
        let one = |file: &str| Artifact::One(file.to_owned());
        assert_eq!(
            map["prog"]["linux-x86_64"],
            one("prog-v{version}-linux-x86_64")
        );
        assert_eq!(map["tui"]["linux-x64"], one("tui-v{version}-linux-x64"));
        assert!(artifact_map(&specs, &[], &[], None).is_err());
        assert!(artifact_map(&["linux-x86_64".to_owned()], &[], &[], Some("prog")).is_err());
    }
}
