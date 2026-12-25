//! The float of first-party git dependencies happens OUTSIDE the declared source (HR1) and moves
//! only the selected first-party packages (HR2): `ccid float --into`, `ccid check` and
//! `ccid cached` against a real local git dependency served through `url.*.insteadOf` (no
//! network), with a real Cargo behind an argv-recording shim.
#![cfg(unix)]

use crate::Command;
use serde_json::Value;
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Output,
};
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_ccid");
const DEP: &str = "https://forge.example/org/dep";
const FOREIGN: &str = "https://forge.example/other/x";
const DEP_SPEC: &str = "update -p git+https://forge.example/org/dep?branch=main#dep@0.1.0";
const JUDGE: &str = "update --workspace --locked --color never";
const OFFLINE_JUDGE: &str = "update --workspace --locked --offline --color never";

fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=float-test",
            "-c",
            "user.email=float-test@example.invalid",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit_all(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn text(output: &Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The real Cargo: the one running this test, else the first on PATH.
fn real_cargo() -> PathBuf {
    std::env::var_os("CARGO")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .map(|directory| directory.join("cargo"))
                .find(|candidate| candidate.is_file())
        })
        .expect("cargo")
}

/// Two crates served from bare repositories (`dep` first-party, `x` third-party), a consumer
/// whose lock pins both at their first commit, fleet data naming `https://forge.example/org/`.
struct World {
    temp: TempDir,
    channel: PathBuf,
    consumer: PathBuf,
    /// The first commit of `dep`, which the consumer's lock pins.
    pinned: String,
}

impl World {
    fn new(forge_hosts: &[&str]) -> Self {
        let temp = TempDir::new().unwrap();
        let world = Self {
            channel: temp.path().join("channel.json"),
            consumer: temp.path().join("consumer"),
            pinned: String::new(),
            temp,
        };
        fs::write(
            &world.channel,
            serde_json::json!({"fleet": {
                "schema": 1,
                "forge_hosts": forge_hosts,
                "first_party": ["https://forge.example/org/"],
            }})
            .to_string(),
        )
        .unwrap();
        let shim = world.temp.path().join("shim");
        fs::create_dir(&shim).unwrap();
        let script = shim.join("cargo");
        crate::write_program(
            &script,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FLOAT_TEST_CARGO_LOG\"\nexec \"$FLOAT_TEST_REAL_CARGO\" \"$@\"\n",
        );
        for directory in ["home", "cargo-home", "tmp", "target"] {
            fs::create_dir(world.temp.path().join(directory)).unwrap();
            fs::set_permissions(
                world.temp.path().join(directory),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let mut world = world;
        world.pinned = world.publish("dep", "1");
        world.publish("x", "1");
        let consumer = &world.consumer;
        fs::create_dir_all(consumer.join("src")).unwrap();
        fs::create_dir_all(consumer.join(".ci")).unwrap();
        fs::write(
            consumer.join("Cargo.toml"),
            format!(
                "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep = {{ git = \"{DEP}\", branch = \"main\" }}\nx = {{ git = \"{FOREIGN}\", branch = \"main\" }}\n"
            ),
        )
        .unwrap();
        fs::write(consumer.join("src/lib.rs"), "").unwrap();
        fs::write(consumer.join(".gitignore"), ".ccid/\n.moon/\nmoon.yml\n").unwrap();
        // What the check builds: the dep commit of the lock in its working directory, and what
        // git says about the tree it runs in.
        fs::write(
            consumer.join("show.sh"),
            "set -eu\nawk '/^name = \"dep\"$/ {f=1} f && /^source = / {print \"dep-source=\" $3; exit}' Cargo.lock\necho \"head=$(git rev-parse HEAD)\"\necho \"files=$(git ls-files | tr '\\n' ' ')\"\n",
        )
        .unwrap();
        fs::write(
            consumer.join(".ci/ccid.toml"),
            "schema = 1\nproject = 'float-fixture'\n\n[checks.show]\nkind = 'commands'\ncommands = [['sh', 'show.sh']]\n",
        )
        .unwrap();
        let generate = Command::new(real_cargo())
            .args(["generate-lockfile", "--quiet"])
            .current_dir(consumer)
            .envs(world.environment())
            .output()
            .unwrap();
        assert!(generate.status.success(), "{}", text(&generate));
        git(consumer, &["init", "-q"]);
        commit_all(consumer, "consumer");
        world
    }

    /// Commit `crate_name` with marker `version` and push it to its bare repository.
    fn publish(&self, crate_name: &str, marker: &str) -> String {
        let work = self.temp.path().join("work").join(crate_name);
        let bare = self
            .temp
            .path()
            .join("git")
            .join(format!("{crate_name}.git"));
        if !work.exists() {
            fs::create_dir_all(work.join("src")).unwrap();
            fs::write(
                work.join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                ),
            )
            .unwrap();
            git(&work, &["init", "-q"]);
            fs::create_dir_all(bare.parent().unwrap()).unwrap();
            git(
                bare.parent().unwrap(),
                &[
                    "init",
                    "-q",
                    "--bare",
                    bare.file_name().unwrap().to_str().unwrap(),
                ],
            );
        }
        fs::write(
            work.join("src/lib.rs"),
            format!("pub fn marker() -> &'static str {{ \"{marker}\" }}\n"),
        )
        .unwrap();
        let commit = commit_all(&work, marker);
        git(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:main"]);
        commit
    }

    fn cargo_log(&self) -> PathBuf {
        self.temp.path().join("cargo.log")
    }

    fn cargo_calls(&self) -> Vec<String> {
        fs::read_to_string(self.cargo_log())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Everything a run needs, isolated from the caller's CI, cache and fleet state: Cargo
    /// reaches the bare repositories through `url.*.insteadOf` via the git CLI.
    fn environment(&self) -> Vec<(OsString, OsString)> {
        let root = self.temp.path();
        let path = std::env::join_paths(
            std::iter::once(root.join("shim"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut environment: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), path),
            ("CARGO_HOME".into(), root.join("cargo-home").into()),
            ("CARGO_TARGET_DIR".into(), root.join("target").into()),
            ("CARGO_NET_GIT_FETCH_WITH_CLI".into(), "true".into()),
            ("TMPDIR".into(), root.join("tmp").into()),
            ("GIT_CONFIG_COUNT".into(), "2".into()),
            (
                "GIT_CONFIG_KEY_0".into(),
                format!("url.file://{}/git/dep.git.insteadOf", root.display()).into(),
            ),
            ("GIT_CONFIG_VALUE_0".into(), DEP.into()),
            (
                "GIT_CONFIG_KEY_1".into(),
                format!("url.file://{}/git/x.git.insteadOf", root.display()).into(),
            ),
            ("GIT_CONFIG_VALUE_1".into(), FOREIGN.into()),
            ("FLOAT_TEST_CARGO_LOG".into(), self.cargo_log().into()),
            ("FLOAT_TEST_REAL_CARGO".into(), real_cargo().into()),
            ("CI_JOBS".into(), "1".into()),
            ("CI_NIX_JOBS".into(), "1".into()),
            ("CI_TIMEOUT".into(), "300".into()),
        ];
        environment.push(("CCID_FLEET_FILE".into(), self.channel.clone().into()));
        environment
    }

    fn ccid(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command.args(args).current_dir(&self.consumer);
        for name in [
            "CCID_RESULT_CACHE",
            "CCID_REMOTE_CACHE",
            "CCID_CACHE_CHILD",
            "CCID_CACHE_REPLAY_ONLY",
            "CCID_TARGET_LOCK_HELD",
            "CCID_RECEIPT",
            "CCID_CHANNEL_FILE",
            "CCID_FLEET_DIGEST",
            "CCID_FLEET_KEYED",
            "CCID_FORGE_HOSTS",
            "CCID_GIT_RESOLUTION",
            "CCID_RESOLVED_LOCKS",
            "CI",
            "CI_COMMIT_SHA",
            "CI_REPOSITORY_URL",
            "CI_MIN_AVAILABLE_MB",
            "CI_MEMORY_MB",
            "CI_MEMORY_PER_JOB_MB",
            "XDG_RUNTIME_DIR",
        ] {
            command.env_remove(name);
        }
        command.envs(self.environment());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.ccid(args).output().unwrap()
    }

    fn lock(&self) -> Vec<u8> {
        fs::read(self.consumer.join("Cargo.lock")).unwrap()
    }

    /// cmnp's declared-source digest of the consumer (every `git ls-files --cached --others`
    /// file, `Cargo.lock` included): what a moon task is keyed on and checked against.
    fn source_digest(&self) -> String {
        let check = cmnp::executor::Check {
            kind: "commands".into(),
            commands: vec![vec!["sh".into(), "show.sh".into()]],
            ..Default::default()
        };
        cmnp::inputs::source_digest(&self.consumer, &check, &std::env::vars_os().collect()).unwrap()
    }

    /// The declared source as one value: cmnp's digest and the raw lock bytes.
    fn declared(&self) -> (String, Vec<u8>) {
        (self.source_digest(), self.lock())
    }

    fn float(&self, into: &Path) -> Value {
        let output = self.run(&["float", "--repo", ".", "--into", into.to_str().unwrap()]);
        assert!(output.status.success(), "{}", text(&output));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "one JSON line: {stdout}");
        serde_json::from_str(lines[0]).unwrap()
    }
}

fn source_of(lock: &[u8], name: &str) -> String {
    let lock: toml::Value = toml::from_str(std::str::from_utf8(lock).unwrap()).unwrap();
    lock["package"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"].as_str() == Some(name))
        .and_then(|package| package["source"].as_str())
        .unwrap()
        .to_owned()
}

fn events(output: &Output, name: &str) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["event"] == name)
        .collect()
}

#[test]
fn float_into_resolves_outside_and_moves_only_the_first_party_package() {
    let world = World::new(&["forge.example"]);
    let declared = world.declared();
    let newest = world.publish("dep", "2");
    let foreign_pin = source_of(&world.lock(), "x");
    world.publish("x", "2");
    let out = world.temp.path().join("resolved");
    let line = world.float(&out);
    assert_eq!(line["packages"], 1, "{line}");
    let digest = line["digest"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert_eq!(
        line["commits"][format!("Cargo.lock:dep:{DEP}")],
        newest.as_str(),
        "{line}"
    );
    let resolved = fs::read(out.join("Cargo.lock")).unwrap();
    assert_eq!(
        source_of(&resolved, "dep"),
        format!("git+{DEP}?branch=main#{newest}")
    );
    // HR2: the third-party git package keeps its pin although its branch moved too, and Cargo
    // is asked only to judge the replaced lock (`update --workspace --locked`): no
    // `update -p` re-resolution runs.
    assert_eq!(source_of(&resolved, "x"), foreign_pin);
    assert_eq!(world.cargo_calls(), [JUDGE]);
    assert_eq!(line["third_party"], serde_json::json!([]));
    // HR1: the declared source is byte-identical.
    assert_eq!(world.declared(), declared);
    assert!(source_of(&world.lock(), "dep").ends_with(&world.pinned));
}

#[test]
fn check_builds_the_float_in_a_stage_and_never_writes_the_checkout() {
    let world = World::new(&["forge.example"]);
    let declared = world.declared();
    let head = git(&world.consumer, &["rev-parse", "HEAD"]);
    let listed = git(&world.consumer, &["ls-files"]).replace('\n', " ");
    let newest = world.publish("dep", "2");
    world.publish("x", "2");
    let output = world.run(&["check", "--repo", ".", "--check", "show"]);
    assert!(output.status.success(), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    // The check built the newest first-party commit ...
    assert!(
        stdout.contains(&format!("dep-source=\"git+{DEP}?branch=main#{newest}\"")),
        "{}",
        text(&output)
    );
    // ... in a stage whose git names the real commit and lists the committed tree.
    assert!(
        stdout.contains(&format!("head={head}")),
        "{}",
        text(&output)
    );
    assert!(
        stdout.contains(&format!("files={listed} ")),
        "{}",
        text(&output)
    );
    assert_eq!(events(&output, "float-resolve").len(), 1);
    assert_eq!(events(&output, "float-stage").len(), 1);
    assert!(events(&output, "float-locks-moved").is_empty());
    assert_eq!(world.cargo_calls(), [JUDGE]);
    // HR1: the checkout (and its repository) stays exactly as committed.
    assert_eq!(world.declared(), declared);
    assert_eq!(
        git(
            &world.consumer,
            &["status", "--porcelain", "--untracked-files=all"]
        ),
        ""
    );
    assert!(!world.consumer.join(".git/worktrees").exists());
}

#[test]
fn cached_builds_the_float_through_the_executor_and_never_writes_the_checkout() {
    let world = World::new(&["forge.example"]);
    let declared = world.declared();
    let newest = world.publish("dep", "2");
    // `--force` takes cmnp's uncached route whether or not moon is installed: the child
    // `ccid check` must build the parent's float from the hand-over, never resolve again.
    let output = world.run(&["cached", "--repo", ".", "--check", "show", "--force"]);
    assert!(output.status.success(), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("dep-source=\"git+{DEP}?branch=main#{newest}\"")),
        "{}",
        text(&output)
    );
    assert_eq!(events(&output, "float-resolve").len(), 1, "one float");
    assert_eq!(world.cargo_calls(), [JUDGE], "the child never resolves");
    assert_eq!(world.declared(), declared);
}

/// A float that cannot resolve (the dependency's repository is gone or unreadable) must say why on stderr before it exits 2: a run that dies silently leaves a CI log that ends at
/// the `scratch-root` event (careervector-cli runs 76 and 77, 2026-11-16).
#[test]
fn a_float_failure_prints_the_reason_and_exits_two() {
    let world = World::new(&["forge.example"]);
    fs::remove_dir_all(world.temp.path().join("git/dep.git")).unwrap();
    for arguments in [
        &["cached", "--repo", ".", "--check", "show", "--force"][..],
        &["check", "--repo", ".", "--check", "show"][..],
    ] {
        let output = world.run(arguments);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{arguments:?}: {}",
            text(&output)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr
                .lines()
                .any(|line| line.starts_with("ccid: Dependency float cannot resolve")),
            "{arguments:?} exited 2 without saying why: {}",
            text(&output)
        );
    }
}

#[test]
fn the_resolution_digest_follows_the_dependency_and_never_the_checkout() {
    let world = World::new(&["forge.example"]);
    let declared = world.declared();
    world.publish("dep", "2");
    let first = world.float(&world.temp.path().join("a"));
    let again = world.float(&world.temp.path().join("b"));
    assert_eq!(
        first["digest"], again["digest"],
        "no dependency change, same digest"
    );
    assert_eq!(
        fs::read(world.temp.path().join("a/Cargo.lock")).unwrap(),
        fs::read(world.temp.path().join("b/Cargo.lock")).unwrap()
    );
    let third = world.publish("dep", "3");
    let moved = world.float(&world.temp.path().join("c"));
    assert_ne!(moved["digest"], first["digest"]);
    assert_eq!(
        moved["commits"][format!("Cargo.lock:dep:{DEP}")],
        third.as_str()
    );
    assert_eq!(world.declared(), declared);
    assert_eq!(world.cargo_calls(), [JUDGE, JUDGE, JUDGE]);
}

#[test]
fn a_child_builds_the_handed_over_locks_and_refuses_tampered_ones() {
    let world = World::new(&["forge.example"]);
    let newest = world.publish("dep", "2");
    let hand_over = world.temp.path().join("hand-over");
    let line = world.float(&hand_over);
    let digest = line["digest"].as_str().unwrap().to_owned();
    let calls = world.cargo_calls().len();
    let child = |locks: Option<&Path>| {
        let mut command = world.ccid(&["check", "--repo", ".", "--check", "show"]);
        command
            .env("CCID_CACHE_CHILD", "1")
            .env("CCID_GIT_RESOLUTION", &digest)
            .env_remove("CCID_FLEET_FILE");
        if let Some(locks) = locks {
            command.env("CCID_RESOLVED_LOCKS", locks);
        }
        command.output().unwrap()
    };
    // The moon task builds exactly what it was keyed with, without fleet data or Cargo.
    let output = child(Some(&hand_over));
    assert!(output.status.success(), "{}", text(&output));
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains(&format!("dep-source=\"git+{DEP}?branch=main#{newest}\"")));
    assert_eq!(world.cargo_calls().len(), calls, "never resolves again");
    // A tampered lock is another resolution: exit 2.
    let lock = hand_over.join("Cargo.lock");
    let original = fs::read(&lock).unwrap();
    fs::write(
        &lock,
        String::from_utf8(original.clone())
            .unwrap()
            .replace(&newest, &world.pinned),
    )
    .unwrap();
    let output = child(Some(&hand_over));
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(&digest),
        "{}",
        text(&output)
    );
    // A digest without its locks: exit 2, naming the missing hand-over.
    fs::write(&lock, original).unwrap();
    let output = child(None);
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("CCID_RESOLVED_LOCKS"),
        "{}",
        text(&output)
    );
}

#[test]
fn a_branch_tracking_lock_without_fleet_data_is_refused() {
    let world = World::new(&["forge.example"]);
    let declared = world.declared();
    for args in [
        &["check", "--repo", ".", "--check", "show"][..],
        &["float", "--repo", ".", "--into", "../out"][..],
    ] {
        let output = world
            .ccid(args)
            .env_remove("CCID_FLEET_FILE")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {}", text(&output));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("CCID_FLEET_FILE"),
            "{args:?}: {}",
            text(&output)
        );
    }
    assert!(world.cargo_calls().is_empty());
    assert_eq!(world.declared(), declared);
}

/// A release build runs its checks as `ccid check` with the release tool's mark and no `CCID_FLEET_FILE`
/// (no job runner stands in front of it): the way a check job gets its fleet data must reach it too.
fn release_run(world: &World, mark: &str, state: &Path) -> Output {
    world
        .ccid(&["check", "--repo", ".", "--check", "show"])
        .env_remove("CCID_FLEET_FILE")
        .env_remove("CIDR_CHANNEL_FILE")
        .env_remove("CCID_RELEASE_DIR")
        .env_remove("CIDR_RELEASE_DIR")
        .env("XDG_CACHE_HOME", state)
        .env(mark, world.temp.path().join("release"))
        .output()
        .unwrap()
}

fn shim_copy(world: &World, state: &Path) {
    let directory = state.join("ccid-channel");
    fs::create_dir_all(&directory).unwrap();
    fs::copy(&world.channel, directory.join("last-good.json")).unwrap();
}

#[test]
fn a_release_run_floats_with_the_fleet_data_a_check_job_gets() {
    let world = World::new(&["forge.example"]);
    let newest = world.publish("dep", "2");
    for mark in ["CIDR_RELEASE_DIR", "CCID_RELEASE_DIR"] {
        let state = world.temp.path().join(format!("state-{mark}"));
        shim_copy(&world, &state);
        let output = release_run(&world, mark, &state);
        assert!(output.status.success(), "{mark}: {}", text(&output));
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("dep-source=\"git+{DEP}?branch=main#{newest}\"")),
            "{mark}: {}",
            text(&output)
        );
        // The same report and snapshot a check job has: the data is pinned as `fleet-<digest>.json`.
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("fleet data "),
            "{mark}: {}",
            text(&output)
        );
        let snapshots = fs::read_dir(state.join("ccid-channel"))
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with("fleet-"))
            .count();
        assert_eq!(snapshots, 1, "{mark}");
    }
}

#[test]
fn a_release_run_takes_the_channel_copy_the_release_shim_names() {
    let world = World::new(&["forge.example"]);
    let newest = world.publish("dep", "2");
    // No shim copy in the state directory: only the file the shim exports as CIDR_CHANNEL_FILE.
    let state = world.temp.path().join("state-empty");
    fs::create_dir_all(&state).unwrap();
    let output = world
        .ccid(&["check", "--repo", ".", "--check", "show"])
        .env_remove("CCID_FLEET_FILE")
        .env("XDG_CACHE_HOME", &state)
        .env("CIDR_RELEASE_DIR", world.temp.path().join("release"))
        .env("CIDR_CHANNEL_FILE", &world.channel)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains(&format!("dep-source=\"git+{DEP}?branch=main#{newest}\"")),
        "{}",
        text(&output)
    );
}

#[test]
fn a_release_run_without_a_valid_channel_copy_fails_closed_as_before() {
    let world = World::new(&["forge.example"]);
    let declared = world.declared();
    let expected = "2 branch-tracking git dependencies need fleet data to select the first-party ones: fleet data unavailable: set CCID_FLEET_FILE to a copy of the release channel (channel.json)";
    let nothing = world.temp.path().join("state-none");
    fs::create_dir_all(&nothing).unwrap();
    // A copy without fleet data is no fleet data either.
    let invalid = world.temp.path().join("state-invalid");
    fs::create_dir_all(invalid.join("ccid-channel")).unwrap();
    fs::write(
        invalid.join("ccid-channel/last-good.json"),
        "{\"default\":{}}",
    )
    .unwrap();
    for (state, mark) in [
        (&nothing, "CIDR_RELEASE_DIR"),
        (&invalid, "CCID_RELEASE_DIR"),
    ] {
        let output = release_run(&world, mark, state);
        assert_eq!(output.status.code(), Some(2), "{}", text(&output));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{}",
            text(&output)
        );
    }
    assert!(world.cargo_calls().is_empty());
    assert_eq!(world.declared(), declared);
}

#[test]
fn a_run_that_is_no_release_is_given_no_fleet_data() {
    let world = World::new(&["forge.example"]);
    let state = world.temp.path().join("state-plain");
    shim_copy(&world, &state);
    let output = world
        .ccid(&["check", "--repo", ".", "--check", "show"])
        .env_remove("CCID_FLEET_FILE")
        .env_remove("CCID_RELEASE_DIR")
        .env_remove("CIDR_RELEASE_DIR")
        .env("XDG_CACHE_HOME", &state)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("CCID_FLEET_FILE"),
        "{}",
        text(&output)
    );
}

#[test]
fn a_repository_without_branch_tracking_dependencies_runs_as_before() {
    let world = World::new(&["forge.example"]);
    // One dependency pinned to a revision, no other git dependency: nothing tracks a branch.
    fs::write(
        world.consumer.join("Cargo.toml"),
        format!(
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep = {{ git = \"{DEP}\", rev = \"{}\" }}\n",
            world.pinned
        ),
    )
    .unwrap();
    let generate = Command::new(real_cargo())
        .args(["generate-lockfile", "--quiet"])
        .current_dir(&world.consumer)
        .envs(world.environment())
        .output()
        .unwrap();
    assert!(generate.status.success(), "{}", text(&generate));
    commit_all(&world.consumer, "pinned");
    let declared = world.declared();
    let output = world
        .ccid(&["check", "--repo", ".", "--check", "show"])
        .env_remove("CCID_FLEET_FILE")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(events(&output, "float-resolve").is_empty());
    assert!(events(&output, "float-stage").is_empty());
    assert!(world.cargo_calls().is_empty(), "no Cargo call at all");
    assert_eq!(world.declared(), declared);
}

#[test]
fn into_inside_the_repository_is_refused() {
    let world = World::new(&["forge.example"]);
    world.publish("dep", "2");
    let declared = world.declared();
    for into in ["resolved", ".", "src/locks"] {
        let output = world.run(&["float", "--repo", ".", "--into", into]);
        assert_eq!(output.status.code(), Some(2), "{into}: {}", text(&output));
    }
    assert_eq!(world.declared(), declared);
    assert!(!world.consumer.join("resolved").exists());
}

/// Locks name the canonical forge host while CI checks out through
/// another spelling of it. The repository URL never decides the selection, so lane and CI
/// key the same resolution.
#[test]
fn a_ci_spelling_of_the_forge_host_floats_and_keys_like_the_land() {
    let world = World::new(&["forge.example", "forge.internal.example"]);
    let newest = world.publish("dep", "2");
    let mut digests = Vec::new();
    for (index, url) in [
        "https://forge.internal.example/org/consumer",
        "https://forge.example/org/consumer",
    ]
    .into_iter()
    .enumerate()
    {
        let into = world.temp.path().join(format!("resolved-{index}"));
        let output = world
            .ccid(&["float", "--repo", ".", "--into", into.to_str().unwrap()])
            .env("CI_REPOSITORY_URL", url)
            .output()
            .unwrap();
        assert!(output.status.success(), "{url}: {}", text(&output));
        let line: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(line["packages"], 1, "{url}: {line}");
        assert_eq!(
            line["commits"][format!("Cargo.lock:dep:{DEP}")],
            newest.as_str()
        );
        digests.push((
            line["digest"].clone(),
            fs::read(into.join("Cargo.lock")).unwrap(),
        ));
    }
    assert_eq!(digests[0], digests[1]);
}

/// `ccid cached` with moon and the verdict store: a hit without a dependency change, a miss
/// with another resolution after one, the checkout unchanged and nothing skipped. The moon task
/// receives the resolved locks because cmnp forwards `CCID_RESOLVED_LOCKS` as plumbing.
#[test]
#[ignore = "Run explicitly with CCID_TEST_MOON naming a preinstalled moon"]
fn cached_twice_hits_and_a_new_dependency_commit_misses() {
    let moon = PathBuf::from(std::env::var_os("CCID_TEST_MOON").expect("preinstalled moon"));
    let world = World::new(&["forge.example"]);
    // `show.sh` also asks git for HEAD and the file list: the purity scan reads that as commit
    // provenance, which never gets a content verdict. This test is about the caches, so its
    // check only reports the dependency commit it builds.
    fs::write(
        world.consumer.join("show.sh"),
        "set -eu\nawk '/^name = \"dep\"$/ {f=1} f && /^source = / {print \"dep-source=\" $3; exit}' Cargo.lock\n",
    )
    .unwrap();
    commit_all(&world.consumer, "content only");
    let store = world.temp.path().join("results");
    fs::create_dir(&store).unwrap();
    let declared = world.declared();
    world.publish("dep", "2");
    let run = || {
        let path = std::env::join_paths(
            [
                world.temp.path().join("shim"),
                Path::new(BINARY).parent().unwrap().to_path_buf(),
                moon.parent().unwrap().to_path_buf(),
            ]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        world
            .ccid(&["cached", "--repo", ".", "--check", "show"])
            .env("PATH", path)
            .env("CCID_RESULT_CACHE", &store)
            .output()
            .unwrap()
    };
    let digest_of = |output: &Output| events(output, "float-resolve")[0]["digest"].clone();
    let first = run();
    println!("--- first ---\n{}", text(&first));
    assert!(first.status.success(), "{}", text(&first));
    let second = run();
    println!("--- second ---\n{}", text(&second));
    assert!(second.status.success(), "{}", text(&second));
    assert_eq!(digest_of(&first), digest_of(&second));
    assert!(
        events(&second, "cache-check")
            .iter()
            .any(|event| event["verdict"] == "hit"),
        "{}",
        text(&second)
    );
    world.publish("dep", "3");
    let third = run();
    assert!(third.status.success(), "{}", text(&third));
    assert_ne!(digest_of(&third), digest_of(&first));
    assert!(!events(&third, "cache-check")
        .iter()
        .any(|event| event["verdict"] == "hit"));
    for output in [&first, &second, &third] {
        assert!(
            events(output, "cache-publication-skipped").is_empty(),
            "{}",
            text(output)
        );
        assert!(
            events(output, "verdict-skipped").is_empty(),
            "{}",
            text(output)
        );
    }
    assert_eq!(world.declared(), declared);
}

// ---------------------------------------------------------------------------
// The edge case: a float must not re-choose the edges of foreign (registry)
// packages whose version does not change. The fixture is fully offline: a
// local registry built in the temporary directory and the first-party git
// dependency as a bare repository reached through `url.*.insteadOf`; the
// real Cargo runs behind the same argv-recording shim as above.

fn registry_index_path(reg: &Path, name: &str) -> PathBuf {
    let relative = if name.len() == 1 {
        PathBuf::from("1").join(name)
    } else if name.len() == 2 {
        PathBuf::from("2").join(name)
    } else if name.len() == 3 {
        PathBuf::from("3").join(&name[..1]).join(name)
    } else {
        PathBuf::from(&name[0..2]).join(&name[2..4]).join(name)
    };
    reg.join("index").join(relative)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// One registry crate version, packaged and placed in the local registry.
fn registry_crate(
    world: &Path,
    reg: &Path,
    name: &str,
    version: &str,
    toml_deps: &str,
    index_deps: &[(&str, &str)],
) {
    let dir = world.join("build").join(format!("{name}-{version}"));
    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n[workspace]\n{toml_deps}"),
    )
    .unwrap();
    fs::write(
        src.join("lib.rs"),
        format!("pub fn v() -> &'static str {{ \"{version}\" }}\n"),
    )
    .unwrap();
    let config1 = "source.crates-io.replace-with=\"local\"".to_owned();
    let config2 = format!("source.local.local-registry=\"{}\"", reg.display());
    let packaged = Command::new(real_cargo())
        .args([
            "package",
            "--offline",
            "--allow-dirty",
            "--no-verify",
            "--config",
            &config1,
            "--config",
            &config2,
        ])
        .current_dir(&dir)
        .env("CARGO_HOME", world.join("cargo-home-build"))
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .output()
        .unwrap();
    assert!(
        packaged.status.success(),
        "{name} {version}: {}",
        text(&packaged)
    );
    let artifact = dir
        .join("target/package")
        .join(format!("{name}-{version}.crate"));
    let bytes = fs::read(&artifact).unwrap();
    fs::copy(&artifact, reg.join(format!("{name}-{version}.crate"))).unwrap();
    let deps: Vec<Value> = index_deps
        .iter()
        .map(|(dep_name, req)| {
            serde_json::json!({
                "name": dep_name, "req": req, "features": [], "optional": false,
                "default_features": true, "target": null, "kind": "normal",
                "registry": null, "package": null, "explicit_name_in_toml": false,
            })
        })
        .collect();
    let entry = serde_json::json!({
        "name": name, "vers": version, "deps": deps, "cksum": sha256_hex(&bytes),
        "features": {}, "yanked": false, "links": null,
    });
    let index_path = registry_index_path(reg, name);
    fs::create_dir_all(index_path.parent().unwrap()).unwrap();
    let mut lines: Vec<String> = fs::read_to_string(&index_path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .filter(|line| {
            serde_json::from_str::<Value>(line)
                .map(|v| v["vers"].as_str() != Some(version))
                .unwrap_or(true)
        })
        .collect();
    lines.push(entry.to_string());
    fs::write(&index_path, format!("{}\n", lines.join("\n"))).unwrap();
}

/// A consumer of first-party `dep` (git) and the registry packages below, whose
/// committed lock is rewritten by hand to connect `foreign` to `shared 0.1.0` —
/// not the edge cargo chooses on its own (`shared 0.2.0`, which both `foreign`'s
/// range requirement and the consumer's own `shared = "0.2"` allow) — so a plain
/// `cargo update -p` visibly moves it.
struct EdgeWorld {
    temp: TempDir,
    channel: PathBuf,
    consumer: PathBuf,
    dep_work: PathBuf,
    dep_base: String,
}

impl EdgeWorld {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        for dir in ["cargo-home", "tmp", "target", "shim"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("channel.json"),
            serde_json::json!({"fleet": {
                "schema": 1,
                "forge_hosts": ["forge.example"],
                "first_party": ["https://forge.example/org/"],
            }})
            .to_string(),
        )
        .unwrap();
        crate::write_program(
            &root.join("shim/cargo"),
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FLOAT_TEST_CARGO_LOG\"\nexec \"$FLOAT_TEST_REAL_CARGO\" \"$@\"\n",
        );
        let reg = root.join("reg");
        fs::create_dir_all(&reg).unwrap();
        for version in ["0.1.0", "0.1.1", "0.2.0"] {
            registry_crate(root, &reg, "shared", version, "", &[]);
        }
        registry_crate(
            root,
            &reg,
            "foreign",
            "0.1.0",
            "[dependencies]\nshared = \">=0.1.0, <0.3.0\"\n",
            &[("shared", ">=0.1.0, <0.3.0")],
        );
        registry_crate(
            root,
            &reg,
            "foreign",
            "0.1.1",
            "[dependencies]\nshared = \">=0.1.0, <0.3.0\"\n",
            &[("shared", ">=0.1.0, <0.3.0")],
        );
        registry_crate(root, &reg, "extra", "0.1.0", "", &[]);
        registry_crate(
            root,
            &reg,
            "other",
            "0.1.0",
            "[dependencies]\nshared = \"=0.1.0\"\n",
            &[("shared", "=0.1.0")],
        );
        let dep_work = root.join("work/dep");
        fs::create_dir_all(dep_work.join("src")).unwrap();
        fs::write(
            dep_work.join("Cargo.toml"),
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[dependencies]\nforeign = \"=0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            dep_work.join("src/lib.rs"),
            "pub fn marker() -> &'static str { \"1\" }\n",
        )
        .unwrap();
        git(&dep_work, &["init", "-q", "-b", "main"]);
        git(
            &dep_work,
            &["commit", "-q", "--allow-empty", "-m", "bootstrap"],
        );
        git(&dep_work, &["add", "-A"]);
        git(&dep_work, &["commit", "-q", "-m", "one"]);
        let dep_base = git(&dep_work, &["rev-parse", "HEAD"]);
        let bare = root.join("git/dep.git");
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            bare.parent().unwrap(),
            &["init", "-q", "--bare", "-b", "main", "dep.git"],
        );
        git(
            &dep_work,
            &["push", "-q", bare.to_str().unwrap(), "HEAD:main"],
        );
        let consumer = root.join("consumer");
        fs::create_dir_all(consumer.join("src")).unwrap();
        fs::create_dir_all(consumer.join(".cargo")).unwrap();
        fs::create_dir_all(consumer.join(".ci")).unwrap();
        fs::write(consumer.join("src/lib.rs"), "").unwrap();
        fs::write(
            consumer.join(".cargo/config.toml"),
            format!("[source.crates-io]\nreplace-with = \"local\"\n[source.local]\nlocal-registry = \"{}\"\n", reg.display()),
        )
        .unwrap();
        fs::write(
            consumer.join(".ci/ccid.toml"),
            "schema = 1\nproject = 'float-edge-fixture'\n\n[checks.show]\nkind = 'commands'\ncommands = [['true']]\n",
        )
        .unwrap();
        fs::write(
            consumer.join("Cargo.toml"),
            format!("[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[dependencies]\ndep = {{ git = \"{DEP}\", branch = \"main\" }}\nshared = \"0.2\"\nother = \"0.1\"\n"),
        )
        .unwrap();
        let channel = root.join("channel.json");
        let world = Self {
            temp,
            channel,
            consumer,
            dep_work,
            dep_base,
        };
        let generate = Command::new(real_cargo())
            .args(["generate-lockfile", "--quiet"])
            .current_dir(&world.consumer)
            .envs(world.environment())
            .output()
            .unwrap();
        assert!(generate.status.success(), "{}", text(&generate));
        // Hand-write the lock so `foreign` points at `shared 0.1.0`: cargo prefers
        // 0.2.0, so this edge is one a plain update would move. The lock still
        // resolves (both versions satisfy every requirement in the tree).
        let generated = fs::read_to_string(world.consumer.join("Cargo.lock")).unwrap();
        let hand_written = generated.replace("\"shared 0.2.0\",", "\"shared 0.1.0\",");
        assert_ne!(
            hand_written, generated,
            "the fixture rewrites the foreign edge"
        );
        fs::write(world.consumer.join("Cargo.lock"), hand_written).unwrap();
        git(&world.consumer, &["init", "-q"]);
        commit_all(&world.consumer, "consumer");
        world
    }

    /// Move `dep` to a new head with the given package version and `[dependencies]` body.
    fn move_dep(&self, version: &str, dependencies: &str) -> String {
        git(&self.dep_work, &["reset", "-q", "--hard", &self.dep_base]);
        fs::write(
            self.dep_work.join("Cargo.toml"),
            format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2021\"\n[workspace]\n[dependencies]\n{dependencies}"),
        )
        .unwrap();
        fs::write(
            self.dep_work.join("src/lib.rs"),
            "pub fn marker() -> &'static str { \"2\" }\n",
        )
        .unwrap();
        git(&self.dep_work, &["add", "-A"]);
        git(&self.dep_work, &["commit", "-q", "-m", "two"]);
        let head = git(&self.dep_work, &["rev-parse", "HEAD"]);
        git(
            &self.dep_work,
            &[
                "push",
                "-q",
                "-f",
                self.temp.path().join("git/dep.git").to_str().unwrap(),
                "HEAD:main",
            ],
        );
        head
    }

    fn environment(&self) -> Vec<(OsString, OsString)> {
        let root = self.temp.path();
        let path = std::env::join_paths(
            std::iter::once(root.join("shim"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        vec![
            ("PATH".into(), path),
            ("CARGO_HOME".into(), root.join("cargo-home").into()),
            ("CARGO_TARGET_DIR".into(), root.join("target").into()),
            ("CARGO_NET_GIT_FETCH_WITH_CLI".into(), "true".into()),
            ("TMPDIR".into(), root.join("tmp").into()),
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            (
                "GIT_CONFIG_KEY_0".into(),
                format!("url.file://{}/git/dep.git.insteadOf", root.display()).into(),
            ),
            ("GIT_CONFIG_VALUE_0".into(), DEP.into()),
            ("FLOAT_TEST_CARGO_LOG".into(), self.cargo_log().into()),
            ("FLOAT_TEST_REAL_CARGO".into(), real_cargo().into()),
            ("CCID_FLEET_FILE".into(), self.channel.clone().into()),
            ("CI_JOBS".into(), "1".into()),
            ("CI_NIX_JOBS".into(), "1".into()),
            ("CI_TIMEOUT".into(), "300".into()),
        ]
    }

    fn cargo_log(&self) -> PathBuf {
        self.temp.path().join("cargo.log")
    }

    fn cargo_calls(&self) -> Vec<String> {
        fs::read_to_string(self.cargo_log())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn lock(&self) -> Vec<u8> {
        fs::read(self.consumer.join("Cargo.lock")).unwrap()
    }

    fn float_into(&self, into: &Path) -> Output {
        let mut command = Command::new(BINARY);
        command
            .args(["float", "--repo", ".", "--into", into.to_str().unwrap()])
            .current_dir(&self.consumer);
        for name in [
            "CCID_GIT_RESOLUTION",
            "CCID_RESOLVED_LOCKS",
            "CCID_RESULT_CACHE",
            "CCID_CACHE_CHILD",
            "CI_COMMIT_SHA",
            "CI_REPOSITORY_URL",
        ] {
            command.env_remove(name);
        }
        command.envs(self.environment());
        command.output().unwrap()
    }

    fn float(&self) -> (Value, Vec<u8>) {
        let into = self.temp.path().join("resolved");
        let output = self.float_into(&into);
        assert!(output.status.success(), "{}", text(&output));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "one JSON line: {stdout}");
        let line: Value = serde_json::from_str(lines[0]).unwrap();
        (line, fs::read(into.join("Cargo.lock")).unwrap())
    }
}

fn version_of(lock: &[u8], name: &str) -> Option<String> {
    let value: toml::Value = toml::from_str(std::str::from_utf8(lock).unwrap()).unwrap();
    value["package"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|package| package["name"].as_str() == Some(name))
        .filter_map(|package| package["version"].as_str().map(str::to_owned))
        .next()
}

fn dependencies_of(lock: &[u8], name: &str, version: &str) -> Vec<String> {
    let value: toml::Value = toml::from_str(std::str::from_utf8(lock).unwrap()).unwrap();
    value["package"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| {
            package["name"].as_str() == Some(name) && package["version"].as_str() == Some(version)
        })
        .and_then(|package| package["dependencies"].as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// (a) The edge case: `foreign`'s range requirement allows both `shared`
/// versions in the lock and the committed hand-written edge is `shared 0.1.0`,
/// not the one cargo would choose; a float of `dep` must keep that edge. The
/// premise shows a plain `cargo update -p` moves it; the hand-written lock
/// itself is refused by the judge, so the edge is kept by the fallback's
/// put-back. RED on 924553d7 (no judge, no put-back: `shared 0.2.0`).
#[test]
fn float_keeps_a_foreign_edge_its_range_requirement_does_not_force() {
    let world = EdgeWorld::new();
    let committed = world.lock();
    assert_eq!(
        dependencies_of(&committed, "foreign", "0.1.0"),
        ["shared 0.1.0"],
        "the fixture connects foreign to the older shared, by hand"
    );
    let newest = world.move_dep("0.1.0", "foreign = \"=0.1.0\"\n");
    // The premise, shown before ccid runs: a plain `cargo update -p` in a copy
    // of the consumer moves the hand-written edge to cargo's choice.
    let copy_root = world.temp.path().join("plain-copy");
    fs::create_dir(&copy_root).unwrap();
    for entry in ["Cargo.toml", "Cargo.lock", "src", ".cargo"] {
        let from = world.consumer.join(entry);
        let to = copy_root.join(entry);
        if from.is_dir() {
            fs::create_dir_all(&to).unwrap();
            for file in fs::read_dir(&from).unwrap() {
                let file = file.unwrap();
                fs::copy(file.path(), to.join(file.file_name())).unwrap();
            }
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
    let plain = Command::new(real_cargo())
        .args([
            "update",
            "-p",
            "git+https://forge.example/org/dep?branch=main#dep@0.1.0",
        ])
        .current_dir(&copy_root)
        .envs(world.environment())
        .output()
        .unwrap();
    assert!(plain.status.success(), "{}", text(&plain));
    let plain_lock = fs::read(copy_root.join("Cargo.lock")).unwrap();
    assert_eq!(
        dependencies_of(&plain_lock, "foreign", "0.1.0"),
        ["shared 0.2.0"],
        "a plain cargo update -p moves the hand-written edge"
    );
    let (line, resolved) = world.float();
    assert_eq!(line["packages"], 1, "{line}");
    assert_eq!(
        line["commits"][format!("Cargo.lock:dep:{DEP}")],
        newest.as_str(),
        "{line}"
    );
    assert_eq!(
        dependencies_of(&resolved, "foreign", "0.1.0"),
        ["shared 0.1.0"],
        "the hand-written edge stays although the requirement allows both"
    );
    assert_eq!(line["third_party"], serde_json::json!([]), "{line}");
    assert_eq!(
        world.cargo_calls(),
        [JUDGE, DEP_SPEC, OFFLINE_JUDGE],
        "the swap was judged, the fallback re-resolved the edge, and the restored edge was judged offline"
    );
}

/// (b) `dep` moves and adds a new foreign dependency: the swapped lock is
/// refused, the fallback runs, and the foreign edge cargo re-chose is put back.
#[test]
fn float_puts_back_a_rechosen_edge_after_the_fallback() {
    let world = EdgeWorld::new();
    let committed = world.lock();
    assert_eq!(
        dependencies_of(&committed, "foreign", "0.1.0"),
        ["shared 0.1.0"],
        "the fixture connects foreign to the older shared, by hand"
    );
    world.move_dep("0.1.0", "foreign = \"=0.1.0\"\nextra = \"0.1\"\n");
    let (line, resolved) = world.float();
    assert_eq!(
        version_of(&resolved, "extra").as_deref(),
        Some("0.1.0"),
        "{line}"
    );
    assert_eq!(
        dependencies_of(&resolved, "foreign", "0.1.0"),
        ["shared 0.1.0"],
        "the edge cargo re-chose for the unchanged foreign package is put back"
    );
    assert_eq!(
        line["third_party"],
        serde_json::json!([{
            "lock": "Cargo.lock",
            "name": "extra",
            "version": "0.1.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "change": "added",
        }]),
        "{line}"
    );
    assert_eq!(
        world.cargo_calls(),
        [JUDGE, DEP_SPEC, OFFLINE_JUDGE],
        "judge, update -p, judge again offline"
    );
}

/// (c) `dep` changes its version number: the swapped lock is refused and the
/// fallback resolves the new version.
#[test]
fn float_follows_a_version_that_moved_with_the_head() {
    let world = EdgeWorld::new();
    let newest = world.move_dep("0.2.0", "foreign = \"=0.1.0\"\n");
    let (line, resolved) = world.float();
    assert_eq!(
        source_of(&resolved, "dep"),
        format!("git+{DEP}?branch=main#{newest}"),
        "{line}"
    );
    assert_eq!(
        version_of(&resolved, "dep").as_deref(),
        Some("0.2.0"),
        "{line}"
    );
    assert_eq!(
        dependencies_of(&resolved, "foreign", "0.1.0"),
        ["shared 0.1.0"],
        "{line}"
    );
    assert_eq!(line["third_party"], serde_json::json!([]), "{line}");
}

/// (d) The fallback's resolution succeeds but the restored lock cannot be
/// judged: an error, reaching the second judge, never Cargo's result kept
/// silently. `dep` gains `extra` (so the swap is refused and the fallback
/// runs), and the committed lock's registry edge cannot stand with cargo's
/// freshly written result — judged through a shim that refuses every
/// `--offline` judge.
#[test]
fn a_float_whose_restored_lock_cannot_be_judged_is_an_error() {
    let world = EdgeWorld::new();
    world.move_dep("0.1.0", "foreign = \"=0.1.0\"\nextra = \"0.1\"\n");
    // A shim that passes the fallback through and refuses any offline judge.
    let shim = world.temp.path().join("shim-offline");
    fs::create_dir(&shim).unwrap();
    crate::write_program(
        &shim.join("cargo"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FLOAT_TEST_CARGO_LOG\"\ncase \" $* \" in *\" --offline \"*) echo \"offline judge refused\" >&2; exit 101;; esac\nexec \"$FLOAT_TEST_REAL_CARGO\" \"$@\"\n",
    );
    let mut command = Command::new(BINARY);
    command
        .args([
            "float",
            "--repo",
            ".",
            "--into",
            world.temp.path().join("resolved-offline").to_str().unwrap(),
        ])
        .current_dir(&world.consumer);
    for name in [
        "CCID_GIT_RESOLUTION",
        "CCID_RESOLVED_LOCKS",
        "CCID_RESULT_CACHE",
        "CCID_CACHE_CHILD",
        "CI_COMMIT_SHA",
        "CI_REPOSITORY_URL",
    ] {
        command.env_remove(name);
    }
    let mut env = world.environment();
    let path = std::env::join_paths(
        std::iter::once(shim).chain(std::env::split_paths(
            &env.iter()
                .find(|(k, _)| k == "PATH")
                .map(|(_, v)| v.clone())
                .unwrap_or_default(),
        )),
    )
    .unwrap();
    env.retain(|(name, _)| name != "PATH");
    env.push(("PATH".into(), path));
    command.envs(env);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Dependency float cannot resolve"),
        "{}",
        text(&output)
    );
    assert!(
        !world
            .temp
            .path()
            .join("resolved-offline/Cargo.lock")
            .exists(),
        "no lock was written"
    );
    let calls = world.cargo_calls();
    assert!(
        calls.iter().any(|call| call == DEP_SPEC)
            && calls.last().is_some_and(|call| call == OFFLINE_JUDGE),
        "the fallback ran and the second judge refused: {calls:?}"
    );
}

/// (e) Two runs give the same bytes.
#[test]
fn two_floats_of_the_same_world_give_the_same_bytes() {
    let world = EdgeWorld::new();
    world.move_dep("0.1.0", "foreign = \"=0.1.0\"\nextra = \"0.1\"\n");
    let a = world.float_into(&world.temp.path().join("a"));
    assert!(a.status.success(), "{}", text(&a));
    let b = world.float_into(&world.temp.path().join("b"));
    assert!(b.status.success(), "{}", text(&b));
    assert_eq!(a.stdout, b.stdout, "same JSON line");
    assert_eq!(
        fs::read(world.temp.path().join("a/Cargo.lock")).unwrap(),
        fs::read(world.temp.path().join("b/Cargo.lock")).unwrap(),
        "same lock bytes"
    );
}
