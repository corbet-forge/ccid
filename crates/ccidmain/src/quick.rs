//! `ccid check --quick`: what of the declared checks needs no build, in the declared order.
//!
//! What is quick is decided by what a check declares, never by a measured time: the kind of the check and, for a
//! command, the program and subcommand it names. A quick run is no pass of a check: it takes no target lock, reads
//! and writes no cached result or verdict and reports under its own event names. See docs/quick.md.
use crate::{
    budget, cache, checks::cargo_commands, event, failure, fleet, load_manifest, portable_paths,
    read_named, select_checks, set, skips, strings, value, Check, Environment, Result, Runner,
};
use ccidl::runner::CommandFailed;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

/// What a quick run takes of one check.
struct View {
    /// The commands to run, in the check's order.
    run: Vec<Vec<String>>,
    /// What is left out and why, one line each.
    left_out: Vec<String>,
}

/// Whether a command needs no build.
#[derive(Debug, PartialEq)]
enum Need {
    /// It reads committed files only.
    Nothing,
    /// It reads a file an earlier command of the check writes, so it can run only when none of them was left out.
    Earlier,
    /// Anything else: a build, a test, or a program ccid does not know.
    Build,
}

fn need(command: &[String]) -> Need {
    let words: Vec<&str> = command.iter().map(String::as_str).collect();
    let has = |flag: &str| words.contains(&flag);
    let quick = |yes: bool| if yes { Need::Nothing } else { Need::Build };
    match words.as_slice() {
        ["rustup", "run", _, "cargo", rest @ ..] | ["cargo", rest @ ..] => match subcommand(rest) {
            // Without --check, formatting rewrites the sources.
            Some("fmt") => quick(has("--check")),
            Some("deny") => quick(has("check")),
            _ => Need::Build,
        },
        ["rustfmt", ..] => quick(has("--check")),
        ["ccid", "advisories", ..] => Need::Earlier,
        ["ccid", "first-party", ..] if has("--metadata") => Need::Earlier,
        ["ccid", "first-party" | "portable-paths" | "content-pins", ..] => Need::Nothing,
        ["ccid", "render", ..] => quick(has("--check")),
        ["bash" | "sh", flags, script] if flags.starts_with('-') && flags.ends_with('c') => {
            script_need(script)
        }
        _ => Need::Build,
    }
}

/// The cargo subcommand: the first word that is neither an option, the value of one, nor a toolchain.
fn subcommand<'a>(words: &[&'a str]) -> Option<&'a str> {
    let mut words = words.iter();
    while let Some(word) = words.next() {
        if matches!(*word, "--config" | "--color" | "-C" | "-Z") {
            words.next();
        } else if !word.starts_with(['-', '+']) {
            return Some(word);
        }
    }
    None
}

/// A shell script is quick when it is nothing but quick commands, one per line or joined by `&&` or `;`. Anything the
/// shell would do beyond that (pipes, redirections, variables, substitutions, `cd`) makes it unknown.
fn script_need(script: &str) -> Need {
    let joined = script.replace("&&", "\n").replace(';', "\n");
    if joined.contains(['|', '&', '<', '>', '$', '`', '(', ')', '\\']) {
        return Need::Build;
    }
    let mut result = None;
    for line in joined.lines() {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        match words.first().map(String::as_str) {
            None | Some("set") => continue,
            Some(first) if first.starts_with('#') => continue,
            Some(_) => {}
        }
        match need(&words) {
            Need::Build => return Need::Build,
            Need::Earlier => result = Some(Need::Earlier),
            Need::Nothing => {
                result.get_or_insert(Need::Nothing);
            }
        }
    }
    result.unwrap_or(Need::Build)
}

/// The command as a line of the report.
fn line(command: &[String]) -> String {
    command.join(" ").replace('\n', "; ")
}

fn view(name: &str, check: &Check, synthesized: bool) -> Result<View> {
    let mut view = View {
        run: Vec::new(),
        left_out: Vec::new(),
    };
    // The standard check ccid adds itself: a shell line around `ccid portable-paths`.
    if synthesized && name == portable_paths::CHECK {
        view.run = check.commands.clone();
        return Ok(view);
    }
    match check.kind.as_str() {
        "cargo" => {
            let cargo = match check.toolchain.as_deref().unwrap_or("system") {
                "system" => strings(&["cargo"]),
                toolchain => strings(&["rustup", "run", toolchain, "cargo"]),
            };
            let defaults = strings(&["fmt", "test", "clippy"]);
            for action in check.actions.as_ref().unwrap_or(&defaults) {
                if action == "fmt" {
                    let mut only = check.clone();
                    only.actions = Some(vec![action.clone()]);
                    view.run = cargo_commands(&only, &cargo, "1")?;
                } else {
                    view.left_out.push(format!("{action}: compiles"));
                }
            }
        }
        "commands" => {
            for command in &check.commands {
                match need(command) {
                    Need::Nothing => view.run.push(command.clone()),
                    Need::Earlier if view.left_out.is_empty() => view.run.push(command.clone()),
                    Need::Earlier => view.left_out.push(format!(
                        "{}: reads what a command left out may write",
                        line(command)
                    )),
                    Need::Build => view.left_out.push(format!(
                        "{}: not a command known to need no build",
                        line(command)
                    )),
                }
            }
        }
        "javascript" => view
            .left_out
            .push("javascript: a script name does not say what it builds".into()),
        "nix" => view
            .left_out
            .push("nix: evaluating a flake can build".into()),
        kind => view
            .left_out
            .push(format!("{kind}: a build of the release run")),
    }
    Ok(view)
}

/// The names under `[checks]` in the order the manifest writes them.
fn declared_order(bytes: &[u8]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        checks: BTreeMap<String, toml::Spanned<toml::Value>>,
    }
    let probe: Probe = toml::from_str(std::str::from_utf8(bytes)?)?;
    let mut names: Vec<(usize, String)> = probe
        .checks
        .into_iter()
        .map(|(name, table)| (table.span().start, name))
        .collect();
    names.sort();
    Ok(names.into_iter().map(|(_, name)| name).collect())
}

/// Run the parts of the selected checks that need no build, all of them, and answer the exit status of the first red
/// one (0 when all are green). Without selectors every declared check is selected, in the manifest's order.
pub fn run_quick_checks(
    repo: &Path,
    manifest: &Path,
    selectors: &[String],
    plan: bool,
) -> Result<u8> {
    let root = repo.canonicalize()?;
    let declared = declared_order(&read_named(&root.join(manifest))?)?;
    let (manifest, _) = load_manifest(&root, manifest)?;
    let selectors = if selectors.is_empty() {
        let mut all = declared.clone();
        all.extend(
            manifest
                .checks
                .keys()
                .filter(|name| !declared.contains(name))
                .cloned(),
        );
        all
    } else {
        selectors.to_vec()
    };
    let selected = select_checks(&manifest, &selectors)?;

    let mut environment: Environment = std::env::vars_os().collect();
    // As for any check: the checked programs neither write our receipt nor inherit the cache's markers.
    for key in [
        "CCID_RECEIPT",
        "CCID_TOOL_IDENTITY",
        "CCID_CACHE_CHILD",
        "CCID_CACHE_REPLAY_ONLY",
        skips::VARIABLE,
    ] {
        environment.remove(std::ffi::OsStr::new(key));
    }
    cache::apply_canonical_rust_homes(&mut environment);
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(budget(&environment)?.timeout))
        .ok_or_else(|| failure("Check deadline is out of range"))?;

    let (mut ran, mut failed, mut left_out) = (Vec::new(), Vec::new(), Vec::new());
    let mut status = 0;
    for name in &selected {
        let check = &manifest.checks[name];
        let view = view(name, check, !declared.contains(name))?;
        for what in &view.left_out {
            event(json!({"event":"quick-left-out","check":name,"what":what}));
        }
        if view.run.is_empty() {
            left_out.push(name.clone());
            continue;
        }
        if !view.left_out.is_empty() {
            left_out.push(format!("{name} (in part)"));
        }
        ran.push(name.clone());
        let commands: Vec<String> = view.run.iter().map(|command| line(command)).collect();
        event(json!({"event":"quick-check","check":name,"commands":commands}));
        if plan {
            continue;
        }
        let outcome = (|| -> Result<()> {
            let mut environment = environment.clone();
            fleet::bind_selection(
                &manifest.checks,
                std::slice::from_ref(name),
                &mut environment,
                false,
            )?;
            if check.fleet {
                set(&mut environment, fleet::FLEET_KEYED_ENV, "1");
            } else {
                environment.remove(std::ffi::OsStr::new(fleet::FLEET_KEYED_ENV));
            }
            if name == portable_paths::CHECK && value(&environment, "CCID_BIN").is_none() {
                set(&mut environment, "CCID_BIN", std::env::current_exe()?);
            }
            let runner = Runner::until(root.clone(), environment, deadline)?;
            // Every command, so one run shows all there is to repair; the first failure is the check's.
            let mut first = None;
            for command in &view.run {
                if let Err(error) = runner.run(command, false) {
                    eprintln!("ccid: check {name}: {error}");
                    first.get_or_insert(error);
                }
            }
            first.map_or(Ok(()), Err)
        })();
        match outcome {
            Ok(()) => event(json!({"event":"quick-check-success","check":name})),
            Err(error) => {
                eprintln!("ccid: check {name} failed: {error}");
                failed.push(name.clone());
                if status == 0 {
                    status = error
                        .downcast_ref::<CommandFailed>()
                        .and_then(|command| command.code)
                        .and_then(|code| u8::try_from(code).ok())
                        .unwrap_or(2);
                }
            }
        }
    }
    event(
        json!({"event":"quick-summary","plan":plan,"ran":ran,"failed":failed,"left_out":left_out}),
    );
    if ran.is_empty() {
        return Err(failure(
            "No selected check has a part that needs no build; nothing was checked",
        ));
    }
    Ok(status)
}

#[cfg(test)]
mod tests;
