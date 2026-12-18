//! A cached check that needs an ssh fetch is refused when the manifest is rendered.
//!
//! A job that declares `fetch_keys` gets `GIT_SSH_COMMAND` (the key files and the pinned host keys) for its own command. A
//! CACHED check does not: it runs with only its declared environment (`cache_env`, plus the few variables every check is keyed
//! on), because a result keyed on the ambient run state could not be shared. Such a check fails at run time with "Host key
//! verification failed" while an uncached check of the same job, which inherits the environment, fetches the same revision
//! fine. The refusal moves that failure to `ccid render` and `ccid render --check`, with the fix named.
//!
//! The rule is per check and about what the check's OWN commands fetch over ssh: a command of the check (and the repository script
//! it names, one level) that names an ssh URL, an scp-style git address, `GIT_SSH_COMMAND`, or runs `ssh`, `scp` or `sftp`. A fetch
//! over https is not one, and neither is a lock that names an ssh source: a check that only reads such a lock fetches nothing at run
//! time (a cached `lock-sync` of a real repository passes). What cannot be detected: a fetch a tool makes by itself from a lock or
//! manifest (cargo, npm, pip, go, submodules), a script that reaches git through another script, an address built from the
//! environment or a file the check reads, and ssh configured on the runner. Those still fail at run time.

use crate::checks::cache_eligible;
use crate::jobs::Plan;
use crate::{failure, Check, Result};
use regex::Regex;
use std::{collections::BTreeMap, fs, path::Path};

/// Longest script that is read for the scan.
const SCRIPT_LIMIT: u64 = 256 * 1024;

fn scan(text: &str) -> Option<&'static str> {
    let scp = Regex::new(r"\bgit@[A-Za-z0-9._-]+:").expect("a valid pattern");
    if text.contains("GIT_SSH_COMMAND") {
        Some("GIT_SSH_COMMAND")
    } else if text.contains("ssh://") {
        Some("an ssh URL")
    } else if scp.is_match(text) {
        Some("an scp-style git address")
    } else {
        None
    }
}

/// Why the check needs an ssh fetch, when its declaration shows it.
fn reason(repo: &Path, check: &Check) -> Option<String> {
    if check.kind == "cargo" {
        // A cargo check names no command of its own; a lock that names an ssh source is not a fetch of the check.
        return None;
    }
    for command in &check.commands {
        if matches!(
            command.first().map(String::as_str),
            Some("ssh" | "scp" | "sftp")
        ) {
            return Some(format!("it runs {}", command[0]));
        }
        for word in command {
            if let Some(found) = scan(word) {
                return Some(format!("a command names {found}"));
            }
            // One level of repository script: a word that names a plain file of the repository.
            let relative = Path::new(word);
            if word.starts_with('-')
                || relative.is_absolute()
                || relative
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                continue;
            }
            let path = repo.join(relative);
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > SCRIPT_LIMIT {
                continue;
            }
            if let Some(found) = fs::read_to_string(&path).ok().as_deref().and_then(scan) {
                return Some(format!("{word} names {found}"));
            }
        }
    }
    None
}

/// Refuse a job that declares `fetch_keys` and selects a cached check that needs an ssh fetch.
pub(crate) fn refuse(
    repo: &Path,
    checks: &BTreeMap<String, Check>,
    jobs: &BTreeMap<String, Plan>,
) -> Result<()> {
    for plan in jobs.values().filter(|plan| !plan.fetch_keys.is_empty()) {
        for name in &plan.checks {
            let Some(check) = checks.get(name) else {
                continue;
            };
            if !cache_eligible(check) || check.cache_env.iter().any(|v| v == "GIT_SSH_COMMAND") {
                continue;
            }
            if let Some(why) = reason(repo, check) {
                return Err(failure(format!(
                    "check {name} is cached but uses ssh ({why}): job {} declares fetch_keys, and a cached check runs with only its declared environment, so it never gets GIT_SSH_COMMAND. Set cache = false on the check (or declare GIT_SSH_COMMAND in its cache_env, which keys it on a value that changes every run)",
                    plan.job
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(toml: &str) -> Check {
        toml::from_str(toml).unwrap()
    }

    fn plan(name: &str, keys: &[&str], checks: &[&str]) -> (String, Plan) {
        let manifest = format!(
            "schema = 1\nproject = 'demo'\nknown_hosts = [\"h ssh-rsa c3NoLXJzYSB0ZXN0\"]\n[checks.x]\nkind = 'commands'\ncommands = [['true']]\n[jobs.{name}]\nchecks = ['x']\nworkflow = 'ci'\ncommand = ['ccid:run-declared-checks']\nfetch_keys = {keys:?}\n"
        );
        let parsed = crate::parse_manifest(manifest.as_bytes()).unwrap();
        let mut plan = crate::jobs::plan_parsed(&parsed, name, None).unwrap();
        plan.checks = checks.iter().map(|c| (*c).to_owned()).collect();
        (name.to_owned(), plan)
    }

    fn run(repo: &Path, checks: &[(&str, &str)], keys: &[&str]) -> Result<()> {
        let map: BTreeMap<String, Check> = checks
            .iter()
            .map(|(name, toml)| ((*name).to_owned(), check(toml)))
            .collect();
        let names: Vec<&str> = checks.iter().map(|(name, _)| *name).collect();
        let jobs: BTreeMap<String, Plan> = [plan("verify", keys, &names)].into();
        refuse(repo, &map, &jobs)
    }

    #[test]
    fn a_cached_check_that_names_an_ssh_fetch_is_refused_in_a_job_with_fetch_keys() {
        let dir = tempfile::tempdir().unwrap();
        for command in [
            "[['git', 'clone', 'ssh://git@h/o/r.git']]",
            "[['sh', '-c', 'git fetch git@h:o/r.git']]",
            "[['ssh', 'h', 'true']]",
            "[['env', 'GIT_SSH_COMMAND=x', 'true']]",
        ] {
            let error = run(
                dir.path(),
                &[("sync", &format!("kind = 'commands'\ncommands = {command}"))],
                &["READ_KEY"],
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("check sync is cached but uses ssh")
                    && error.contains("cache = false"),
                "{command}: {error}"
            );
        }
    }

    #[test]
    fn the_ways_out_and_the_jobs_it_does_not_concern_pass() {
        let dir = tempfile::tempdir().unwrap();
        let fetch = "kind = 'commands'\ncommands = [['git', 'clone', 'ssh://git@h/o/r.git']]";
        // Uncached, or its own environment declared: fine.
        run(
            dir.path(),
            &[("a", &format!("{fetch}\ncache = false"))],
            &["K"],
        )
        .unwrap();
        run(
            dir.path(),
            &[("a", &format!("{fetch}\ncache_pure = false"))],
            &["K"],
        )
        .unwrap();
        run(
            dir.path(),
            &[("a", &format!("{fetch}\ncache_env = ['GIT_SSH_COMMAND']"))],
            &["K"],
        )
        .unwrap();
        // A job without fetch_keys has no key to withhold.
        run(dir.path(), &[("a", fetch)], &[]).unwrap();
        // A check that fetches nothing.
        run(
            dir.path(),
            &[("a", "kind = 'commands'\ncommands = [['cargo', 'test']]")],
            &["K"],
        )
        .unwrap();
    }

    #[test]
    fn a_script_of_the_repository_is_read_and_a_fetch_over_https_or_a_lock_is_not_a_fetch_over_ssh()
    {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".ci")).unwrap();
        fs::write(
            dir.path().join(".ci/sync.sh"),
            "set -e\ngit fetch ssh://git@h/o/r.git main\n",
        )
        .unwrap();
        let error = run(
            dir.path(),
            &[(
                "sync",
                "kind = 'commands'\ncommands = [['bash', '.ci/sync.sh']]",
            )],
            &["K"],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(".ci/sync.sh names an ssh URL"), "{error}");
        // A path that leaves the repository is not followed.
        run(
            dir.path(),
            &[(
                "sync",
                "kind = 'commands'\ncommands = [['bash', '../.ci/sync.sh']]",
            )],
            &["K"],
        )
        .unwrap();
        // A git fetch over https trips nothing.
        fs::write(
            dir.path().join(".ci/https.sh"),
            "set -e\ngit fetch https://forge.example/o/r.git main\ngit clone https://forge.example/o/s.git\ngit submodule update\n",
        )
        .unwrap();
        run(
            dir.path(),
            &[(
                "pull",
                "kind = 'commands'\ncommands = [['bash', '.ci/https.sh'], ['git', 'fetch', 'https://forge.example/o/r.git']]",
            )],
            &["K"],
        )
        .unwrap();
        // A lock that names an ssh source is not a fetch of the check, cargo or not.
        fs::write(
            dir.path().join("Cargo.lock"),
            "[[package]]\nname = \"x\"\nsource = \"git+ssh://git@h/o/x.git#abc\"\n",
        )
        .unwrap();
        run(dir.path(), &[("t", "kind = 'cargo'")], &["K"]).unwrap();
        run(
            dir.path(),
            &[(
                "lock-sync",
                "kind = 'commands'\ncommands = [['cargo', 'metadata', '--locked']]",
            )],
            &["K"],
        )
        .unwrap();
    }
}
