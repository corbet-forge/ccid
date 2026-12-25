//! Two checks that run the same tests: a notice of `ccid render`, never a failure. See docs/rendering.md.
//!
//! Compared is what decides which tests are built and run: the packages, the features each of them gets, the targets,
//! the platform, the toolchain, the profile and the arguments of the test binaries. A `cargo` check with the `test`
//! action and a `cargo test` command of a `commands` check are read; anything this cannot read for certain is not
//! compared. Coverage runs are not: they build another, instrumented program and judge what no plain run does.
use crate::{Check, Environment};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
};

/// What one test run asks Cargo for, as declared.
#[derive(Default)]
struct Request {
    toolchain: String,
    release: bool,
    workspace: bool,
    all_features: bool,
    no_default_features: bool,
    packages: Vec<String>,
    exclude: Vec<String>,
    features: Vec<String>,
    targets: BTreeSet<String>,
    platform: Vec<String>,
    arguments: Vec<String>,
}

/// What it comes to in this workspace. Two equal values run the same tests.
#[derive(PartialEq)]
struct Tests {
    toolchain: String,
    release: bool,
    features: BTreeMap<String, BTreeSet<String>>,
    targets: BTreeSet<String>,
    platform: Vec<String>,
    arguments: Vec<String>,
}

#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Package>,
    workspace_default_members: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    features: BTreeMap<String, Vec<String>>,
}

fn list(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split([',', ' '])
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
}

/// The request of a `cargo test` command line; `None` for any other command and for an option not known here.
fn command_request(command: &[String]) -> Option<Request> {
    let words: Vec<&str> = command.iter().map(String::as_str).collect();
    let mut request = Request {
        toolchain: "system".into(),
        ..Request::default()
    };
    let rest = match words.as_slice() {
        ["rustup", "run", toolchain, "cargo", "test", rest @ ..] => {
            request.toolchain = (*toolchain).into();
            rest
        }
        ["cargo", toolchain, "test", rest @ ..] if toolchain.starts_with('+') => {
            request.toolchain = toolchain[1..].to_owned();
            rest
        }
        ["cargo", "test", rest @ ..] => rest,
        _ => return None,
    };
    let mut rest = rest.iter();
    while let Some(word) = rest.next() {
        let (flag, joined) = match word.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (*word, None),
        };
        let mut value = || joined.or_else(|| rest.next().copied()).map(str::to_owned);
        match flag {
            "--" => {
                request
                    .arguments
                    .extend(rest.map(|word| (*word).to_owned()));
                break;
            }
            "--locked" | "--offline" | "--frozen" | "--quiet" | "-q" | "--verbose" | "-v"
            | "--no-fail-fast" => {}
            "--color" | "--jobs" | "-j" => {
                value()?;
            }
            "--release" | "-r" => request.release = true,
            "--workspace" => request.workspace = true,
            "--all-features" => request.all_features = true,
            "--no-default-features" => request.no_default_features = true,
            "--package" | "-p" => request.packages.push(value()?),
            "--exclude" => request.exclude.push(value()?),
            "--features" | "-F" => request.features.extend(list(&value()?)),
            "--target" => request.platform.push(value()?),
            "--all-targets" | "--lib" | "--bins" | "--tests" | "--examples" | "--benches"
            | "--doc" => {
                request.targets.insert(flag.into());
            }
            "--bin" | "--test" | "--example" | "--bench" => {
                request.targets.insert(format!("{flag} {}", value()?));
            }
            _ if flag.starts_with('-') => return None,
            // A filter of the test names.
            _ => request.arguments.push(flag.into()),
        }
    }
    Some(request)
}

fn requests(check: &Check) -> Vec<Request> {
    match check.kind.as_str() {
        // A cargo check without `actions` tests.
        "cargo"
            if check
                .actions
                .as_ref()
                .is_none_or(|actions| actions.iter().any(|action| action == "test")) =>
        {
            vec![Request {
                toolchain: check.toolchain.clone().unwrap_or_else(|| "system".into()),
                release: check.release,
                workspace: check.workspace,
                all_features: check.all_features,
                packages: check.packages.clone(),
                exclude: check.exclude.clone(),
                features: check.features.iter().flat_map(|one| list(one)).collect(),
                targets: check
                    .all_targets
                    .then(|| "--all-targets".to_owned())
                    .into_iter()
                    .collect(),
                ..Request::default()
            }]
        }
        "commands" => check
            .commands
            .iter()
            .filter_map(|command| command_request(command))
            .collect(),
        _ => Vec::new(),
    }
}

/// The features a package gets, followed through its own feature table.
fn enabled(workspace: &Workspace, package: &Package, request: &Request) -> BTreeSet<String> {
    let mut wanted: Vec<&str> = Vec::new();
    if request.all_features {
        wanted.extend(package.features.keys().map(String::as_str));
    } else if !request.no_default_features && package.features.contains_key("default") {
        wanted.push("default");
    }
    for feature in &request.features {
        // `member/name` is that member's feature; `dependency/name` reaches whoever uses the dependency.
        match feature.split_once('/') {
            Some((name, one)) if name == package.name => wanted.push(one),
            Some((name, _)) if workspace.packages.iter().any(|other| other.name == name) => {}
            Some(_) => wanted.push(feature),
            None if package.features.contains_key(feature) => wanted.push(feature),
            None => {}
        }
    }
    let mut set = BTreeSet::new();
    while let Some(feature) = wanted.pop() {
        if set.insert(feature.to_owned()) {
            wanted.extend(
                package
                    .features
                    .get(feature)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
    }
    set
}

/// `None` when a named package is not one of the workspace by exactly that name.
fn resolve(workspace: &Workspace, request: Request) -> Option<Tests> {
    let known = |name: &String| {
        workspace
            .packages
            .iter()
            .any(|package| &package.name == name)
    };
    if !request.packages.iter().chain(&request.exclude).all(known) {
        return None;
    }
    let selected = workspace.packages.iter().filter(|package| {
        if !request.packages.is_empty() {
            request.packages.contains(&package.name)
        } else if request.workspace {
            !request.exclude.contains(&package.name)
        } else {
            workspace.workspace_default_members.contains(&package.id)
        }
    });
    Some(Tests {
        features: selected
            .map(|package| (package.name.clone(), enabled(workspace, package, &request)))
            .collect(),
        toolchain: request.toolchain,
        release: request.release,
        targets: request.targets,
        platform: request.platform,
        arguments: request.arguments,
    })
}

/// The workspace as Cargo sees it, without its dependencies: nothing is resolved, fetched or built.
fn workspace(repo: &Path, environment: &Environment) -> Option<Workspace> {
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .current_dir(repo)
        .env_clear()
        .envs(environment)
        .output()
        .ok()?;
    serde_json::from_slice(&output.stdout).ok()
}

/// The keys in which two declarations differ.
fn differences(first: &Check, second: &Check) -> Vec<String> {
    let table = |check: &Check| {
        let value = serde_json::to_value(check).unwrap_or_default();
        value.as_object().cloned().unwrap_or_default()
    };
    let (first, second) = (table(first), table(second));
    let keys: BTreeSet<&String> = first.keys().chain(second.keys()).collect();
    keys.into_iter()
        .filter(|key| first.get(*key) != second.get(*key))
        .cloned()
        .collect()
}

/// One line for every pair of checks that runs the same tests. Without Cargo or a workspace it says nothing.
pub(crate) fn notices(
    repo: &Path,
    checks: &BTreeMap<String, Check>,
    environment: &Environment,
) -> Vec<String> {
    let requests: Vec<(&String, Request)> = checks
        .iter()
        .flat_map(|(name, check)| requests(check).into_iter().map(move |one| (name, one)))
        .collect();
    let mut names = requests.iter().map(|(name, _)| *name);
    let first = names.next();
    if names.all(|name| Some(name) == first) {
        return Vec::new();
    }
    let Some(workspace) = workspace(repo, environment) else {
        return Vec::new();
    };
    let tests: Vec<(&String, Tests)> = requests
        .into_iter()
        .filter_map(|(name, request)| Some((name, resolve(&workspace, request)?)))
        .collect();
    let mut pairs = BTreeSet::new();
    for (index, (first, one)) in tests.iter().enumerate() {
        for (second, other) in &tests[index + 1..] {
            if first != second && one == other {
                pairs.insert((*first, *second));
            }
        }
    }
    pairs
        .into_iter()
        .map(|(first, second)| {
            let differ = differences(&checks[first], &checks[second]);
            let differ = if differ.is_empty() {
                "their declarations are identical".to_owned()
            } else {
                format!("their declarations differ in {}", differ.join(", "))
            };
            format!("checks {first} and {second} run the same tests (same packages, features, targets and toolchain); {differ}")
        })
        .collect()
}

#[cfg(test)]
mod tests;
