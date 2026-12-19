//! `ccid release convert`: `ccid release convert` writes `.ci/release.toml` from `[release]` (F14 step 1).
//!
//! A `[release]` (or `[release.<product>]`) in `.ci/ccid.toml` is the old release flow
//! (`ccid release build|leg|promote`, checks named in the table). `.ci/release.toml` is the
//! new one (the release tool `cidr`, rendered from `[publish]`). This module converts the
//! former into the latter's text, deterministically: one `[[program]]` per release config,
//! each named check kept as a `ccid check --repo . --check <name>` argv.

use super::{Kind, Releases};
use crate::{failure, Result};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write as _,
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The text of `.ci/release.toml`.
#[derive(Serialize)]
struct ReleaseFile {
    program: Vec<Program>,
}

/// One `[[program]]` of `.ci/release.toml` (field order as in the target format).
#[derive(Serialize)]
struct Program {
    name: String,
    kind: String,
    version: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    platforms: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    supported: Vec<String>,
    build: Vec<String>,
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
    artifacts: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    legs: BTreeMap<String, Vec<String>>,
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
/// `artifacts` maps a program name to platform → file-name template.
pub fn convert(
    releases: &Releases,
    name: Option<&str>,
    artifacts: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<String> {
    let mut programs = Vec::new();
    for config in releases.iter() {
        if config.kind == Kind::Library {
            return Err(failure(
                "[release] kind library is not converted yet (F14 step 3)",
            ));
        }
        if !config.registries.is_empty() {
            return Err(failure(
                "[release] registries are not converted yet (F14 step 3)",
            ));
        }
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
            name: program_name,
            kind: "binary".to_owned(),
            version: config.version.clone(),
            platforms: config.platforms.clone(),
            supported: config.supported.clone(),
            build: check_argv(&config.build),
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

/// Parse `--artifact` specs (`[<program>/]<platform>=<template>`; without `<program>/`
/// the spec applies to `name`, the single form's `--name`).
fn artifact_map(
    specs: &[String],
    name: Option<&str>,
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let mut artifacts: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for spec in specs {
        let usage = || {
            failure(format!(
                "--artifact {spec:?}: expected [<program>/]<platform>=<template>"
            ))
        };
        let (lhs, template) = spec.split_once('=').ok_or_else(usage)?;
        let (program, platform) = match lhs.split_once('/') {
            Some((program, platform)) => (program.to_owned(), platform.to_owned()),
            None => {
                let program = name.ok_or_else(|| {
                    failure(format!(
                        "--artifact {spec:?} names no program and --name is not given"
                    ))
                })?;
                (program.to_owned(), lhs.to_owned())
            }
        };
        if program.is_empty() || platform.is_empty() || template.is_empty() {
            return Err(usage());
        }
        // cidr names ONE file per platform: a second one would silently replace the first.
        if let Some(first) = artifacts
            .entry(program.clone())
            .or_default()
            .insert(platform.clone(), template.to_owned())
        {
            return Err(failure(format!(
                "--artifact {program}/{platform} is given twice ({first:?} and {template:?}): cidr names one file per platform"
            )));
        }
    }
    Ok(artifacts)
}

/// `ccid release convert`: print `.ci/release.toml` for the repository, or write it with
/// `--write` (refusing a file that already exists). `.ci/ccid.toml` is never edited.
pub fn run(
    repo: &Path,
    name: Option<&str>,
    artifact_specs: &[String],
    write: bool,
) -> Result<ExitCode> {
    let (manifest, _) = crate::load_manifest(repo, Path::new(".ci/ccid.toml"))?;
    let releases = manifest
        .release
        .as_ref()
        .ok_or_else(|| failure(".ci/ccid.toml declares no [release] to convert"))?;
    let artifacts = artifact_map(artifact_specs, name)?;
    let text = convert(releases, name, &artifacts)?;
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
    ) -> BTreeMap<String, BTreeMap<String, String>> {
        entries
            .iter()
            .map(|(program, map)| {
                (
                    (*program).to_owned(),
                    map.iter()
                        .map(|(platform, template)| {
                            ((*platform).to_owned(), (*template).to_owned())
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

    fn single_artifacts() -> BTreeMap<String, BTreeMap<String, String>> {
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
    fn library_kind_is_refused() {
        let error = convert(
            &releases("kind = \"library\"\nversion = \"Cargo.toml\"\nbuild = [\"pack\"]\n"),
            Some("prog"),
            &BTreeMap::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("[release] kind library is not converted yet (F14 step 3)"),
            "{error}"
        );
    }

    #[test]
    fn registries_are_refused() {
        let text = format!("{SINGLE}registries = [\"crates\"]\n");
        let error = convert(&releases(&text), Some("prog"), &single_artifacts())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("[release] registries are not converted yet (F14 step 3)"),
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
            "prog-v{version}-macos-arm64".to_owned(),
        );
        let error = convert(&releases(SINGLE), Some("prog"), &map)
            .unwrap_err()
            .to_string();
        assert!(error.contains("macos-arm64"), "{error}");
        assert!(error.contains("not a declared platform"), "{error}");
    }

    #[test]
    fn a_second_artifact_for_the_same_platform_is_refused_not_dropped() {
        let specs = [
            "linux-x86_64=a-v{version}".to_owned(),
            "linux-x86_64=b-v{version}".to_owned(),
        ];
        let error = artifact_map(&specs, Some("prog")).unwrap_err().to_string();
        assert!(
            error.contains("prog/linux-x86_64 is given twice"),
            "{error}"
        );
        let specs = [
            "cli/linux-x86_64=a".to_owned(),
            "tui/linux-x86_64=b".to_owned(),
        ];
        assert_eq!(artifact_map(&specs, None).unwrap().len(), 2);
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
        let map = artifact_map(&specs, Some("prog")).unwrap();
        assert_eq!(map["prog"]["linux-x86_64"], "prog-v{version}-linux-x86_64");
        assert_eq!(map["tui"]["linux-x64"], "tui-v{version}-linux-x64");
        assert!(artifact_map(&specs, None).is_err());
        assert!(artifact_map(&["linux-x86_64".to_owned()], Some("prog")).is_err());
    }
}
