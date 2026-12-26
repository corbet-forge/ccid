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
// packages whose version does not change. Fully offline: a local registry in
// the tempdir and the first-party git `dep` as a bare repo via insteadOf.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn reg_crate(root: &Path, name: &str, version: &str, deps: &[(&str, &str)]) {
    let dir = root.join("build").join(format!("{name}-{version}"));
    fs::create_dir_all(dir.join("src")).unwrap();
    let toml = deps
        .iter()
        .map(|(n, r)| format!("{n} = \"{r}\"\n"))
        .collect::<String>();
    let idx = deps.iter().map(|(n, r)| serde_json::json!({"name": n, "req": r, "features": [], "optional": false, "default_features": true, "target": null, "kind": "normal", "registry": null, "package": null, "explicit_name_in_toml": false})).collect::<Vec<_>>();
    fs::write(dir.join("Cargo.toml"), format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n[workspace]\n[dependencies]\n{toml}")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn v() {}\n").unwrap();
    let reg = root.join("reg");
    let cfg = [
        "source.crates-io.replace-with=\"local\"".to_owned(),
        format!("source.local.local-registry=\"{}\"", reg.display()),
    ];
    let out = Command::new(real_cargo())
        .args([
            "package",
            "--offline",
            "--allow-dirty",
            "--no-verify",
            "--config",
            &cfg[0],
            "--config",
            &cfg[1],
        ])
        .current_dir(&dir)
        .env("CARGO_HOME", root.join("ch-build"))
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{name} {version}: {}", text(&out));
    let bytes = fs::read(
        dir.join("target/package")
            .join(format!("{name}-{version}.crate")),
    )
    .unwrap();
    fs::copy(
        dir.join("target/package")
            .join(format!("{name}-{version}.crate")),
        reg.join(format!("{name}-{version}.crate")),
    )
    .unwrap();
    let rel = if name.len() == 1 {
        PathBuf::from("1").join(name)
    } else if name.len() == 2 {
        PathBuf::from("2").join(name)
    } else if name.len() == 3 {
        PathBuf::from("3").join(&name[..1]).join(name)
    } else {
        PathBuf::from(&name[0..2]).join(&name[2..4]).join(name)
    };
    let index = reg.join("index").join(rel);
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    let entry = serde_json::json!({"name": name, "vers": version, "deps": idx, "cksum": sha256_hex(&bytes), "features": {}, "yanked": false, "links": null});
    fs::write(
        &index,
        format!(
            "{}{}\n",
            fs::read_to_string(&index).unwrap_or_default(),
            entry
        ),
    )
    .unwrap();
}
fn rewrite_foreign_edge(lock: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(lock.len()), lock);
    while let Some(at) = rest.find("[[package]]") {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        let end = tail[1..].find("\n[[").map(|n| n + 1).unwrap_or(tail.len());
        let (chunk, next) = tail.split_at(end);
        out.push_str(&if chunk.contains("name = \"foreign\"") {
            chunk.replace("\"shared 0.2.0\"", "\"shared 0.1.0\"")
        } else {
            chunk.to_owned()
        });
        rest = next;
    }
    out.push_str(rest);
    out
}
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
        for d in ["cargo-home", "tmp", "target", "shim", "reg"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("channel.json"), serde_json::json!({"fleet": {"schema": 1, "forge_hosts": ["forge.example"], "first_party": ["https://forge.example/org/"]}}).to_string()).unwrap();
        crate::write_program(&root.join("shim/cargo"), "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FLOAT_TEST_CARGO_LOG\"\nexec \"$FLOAT_TEST_REAL_CARGO\" \"$@\"\n");
        for v in ["0.1.0", "0.1.1", "0.2.0"] {
            reg_crate(root, "shared", v, &[]);
        }
        reg_crate(root, "foreign", "0.1.0", &[("shared", ">=0.1.0, <0.3.0")]);
        reg_crate(root, "extra", "0.1.0", &[]);
        reg_crate(root, "other", "0.1.0", &[("shared", "=0.1.0")]);
        let dep_work = root.join("work/dep");
        fs::create_dir_all(dep_work.join("src")).unwrap();
        fs::write(dep_work.join("Cargo.toml"), "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[dependencies]\nforeign = \"=0.1.0\"\n").unwrap();
        fs::write(dep_work.join("src/lib.rs"), "pub fn marker() {}\n").unwrap();
        git(&dep_work, &["init", "-q", "-b", "main"]);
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
        for d in ["src", ".cargo", ".ci"] {
            fs::create_dir_all(consumer.join(d)).unwrap();
        }
        fs::write(consumer.join("src/lib.rs"), "").unwrap();
        fs::write(consumer.join(".cargo/config.toml"), format!("[source.crates-io]\nreplace-with = \"local\"\n[source.local]\nlocal-registry = \"{}\"\n", root.join("reg").display())).unwrap();
        fs::write(consumer.join(".ci/ccid.toml"), "schema = 1\nproject = 'float-edge-fixture'\n\n[checks.show]\nkind = 'commands'\ncommands = [['true']]\n").unwrap();
        fs::write(consumer.join("Cargo.toml"), format!("[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[dependencies]\ndep = {{ git = \"{DEP}\", branch = \"main\" }}\nshared = \"0.2\"\nother = \"0.1\"\n")).unwrap();
        let channel = root.join("channel.json");
        let w = Self {
            temp,
            channel,
            consumer,
            dep_work,
            dep_base,
        };
        let out = Command::new(real_cargo())
            .args(["generate-lockfile", "--quiet"])
            .current_dir(&w.consumer)
            .envs(w.environment())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        // Only the `foreign` block changes; the lock stays valid (both shared
        // versions satisfy every requirement; consumer keeps shared 0.2.0).
        let generated = fs::read_to_string(w.consumer.join("Cargo.lock")).unwrap();
        let hand = rewrite_foreign_edge(&generated);
        assert_ne!(hand, generated);
        assert!(dependencies_of(hand.as_bytes(), "consumer", "0.1.0")
            .iter()
            .any(|d| d == "shared 0.2.0"));
        fs::write(w.consumer.join("Cargo.lock"), &hand).unwrap();
        let judge = Command::new(real_cargo())
            .args(["update", "--workspace", "--locked", "--color", "never"])
            .current_dir(&w.consumer)
            .envs(w.environment())
            .output()
            .unwrap();
        assert!(
            judge.status.success(),
            "committed lock must be accepted by the judge: {}",
            text(&judge)
        );
        assert_eq!(
            fs::read_to_string(w.consumer.join("Cargo.lock")).unwrap(),
            hand
        );
        git(&w.consumer, &["init", "-q"]);
        commit_all(&w.consumer, "consumer");
        w
    }
    fn move_dep(&self, version: &str, deps: &str) -> String {
        git(&self.dep_work, &["reset", "-q", "--hard", &self.dep_base]);
        fs::write(self.dep_work.join("Cargo.toml"), format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2021\"\n[workspace]\n[dependencies]\n{deps}")).unwrap();
        fs::write(self.dep_work.join("src/lib.rs"), "pub fn marker2() {}\n").unwrap();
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
    fn plain_lock(&self) -> Vec<u8> {
        let copy = self.temp.path().join("plain-copy");
        fs::create_dir(&copy).unwrap();
        for e in ["Cargo.toml", "Cargo.lock", "src", ".cargo"] {
            let (f, t) = (self.consumer.join(e), copy.join(e));
            if f.is_dir() {
                fs::create_dir_all(&t).unwrap();
                for x in fs::read_dir(&f).unwrap() {
                    let x = x.unwrap();
                    fs::copy(x.path(), t.join(x.file_name())).unwrap();
                }
            } else {
                fs::copy(&f, &t).unwrap();
            }
        }
        let out = Command::new(real_cargo())
            .args([
                "update",
                "-p",
                "git+https://forge.example/org/dep?branch=main#dep@0.1.0",
            ])
            .current_dir(&copy)
            .envs(self.environment())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        fs::read(copy.join("Cargo.lock")).unwrap()
    }
    fn environment(&self) -> Vec<(OsString, OsString)> {
        let r = self.temp.path();
        let path = std::env::join_paths(
            std::iter::once(r.join("shim"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        vec![
            ("PATH".into(), path),
            ("CARGO_HOME".into(), r.join("cargo-home").into()),
            ("CARGO_TARGET_DIR".into(), r.join("target").into()),
            ("CARGO_NET_GIT_FETCH_WITH_CLI".into(), "true".into()),
            ("TMPDIR".into(), r.join("tmp").into()),
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            (
                "GIT_CONFIG_KEY_0".into(),
                format!("url.file://{}/git/dep.git.insteadOf", r.display()).into(),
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
    fn float(&self) -> (Value, Vec<u8>) {
        let into = self.temp.path().join("resolved");
        let out = self.float_into(&into);
        assert!(out.status.success(), "{}", text(&out));
        let s = String::from_utf8(out.stdout).unwrap();
        (
            serde_json::from_str(s.lines().next().unwrap()).unwrap(),
            fs::read(into.join("Cargo.lock")).unwrap(),
        )
    }
    fn float_into(&self, into: &Path) -> Output {
        let mut c = Command::new(BINARY);
        c.args(["float", "--repo", ".", "--into", into.to_str().unwrap()])
            .current_dir(&self.consumer);
        for n in [
            "CCID_GIT_RESOLUTION",
            "CCID_RESOLVED_LOCKS",
            "CCID_RESULT_CACHE",
            "CCID_CACHE_CHILD",
            "CI_COMMIT_SHA",
            "CI_REPOSITORY_URL",
        ] {
            c.env_remove(n);
        }
        c.envs(self.environment());
        c.output().unwrap()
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
/// versions in the lock and the committed edge is `shared 0.1.0`, not the one
/// cargo would choose; a float of `dep` must keep that edge. The swapped lock
/// is valid, so the judge accepts it and no fallback runs. RED on 924553d7
/// (no judge: `cargo update -p` alone moves the edge to `shared 0.2.0`).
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
    // The premise, shown before ccid runs: a plain `cargo update -p` on the
    // same lock moves that edge to cargo's choice.
    let plain_lock = world.plain_lock();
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
        [JUDGE],
        "the swap was judged and accepted; no fallback ran"
    );
}

/// (b) `dep` moves and adds a new foreign dependency: the swapped lock is
/// refused (the new dependency is not locked), the committed lock is put back
/// byte for byte and `cargo update -p` alone stands — byte for byte what plain
/// `cargo update -p` writes on the same lock, re-chosen foreign edge included.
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
    // Plain `cargo update -p` on the same committed lock, before ccid runs:
    // the byte-for-byte expectation for the fallback.
    let plain_lock = world.plain_lock();
    assert_eq!(
        dependencies_of(&plain_lock, "foreign", "0.1.0"),
        ["shared 0.2.0"],
        "plain cargo update -p re-chooses the foreign edge"
    );
    let (line, resolved) = world.float();
    assert_eq!(
        version_of(&resolved, "extra").as_deref(),
        Some("0.1.0"),
        "{line}"
    );
    assert_eq!(
        resolved, plain_lock,
        "the fallback lock is byte for byte what cargo update -p alone writes"
    );
    assert_eq!(
        dependencies_of(&resolved, "foreign", "0.1.0"),
        ["shared 0.2.0"],
        "in the fallback cargo may re-choose the foreign edge, as before"
    );
    assert_eq!(
        line["third_party"],
        serde_json::json!([{
            "lock": "Cargo.lock",
            "name": "extra",
            "version": "0.1.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "change": "added",
        }, {
            "lock": "Cargo.lock",
            "name": "foreign",
            "version": "0.1.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "change": "changed",
        }]),
        "{line}"
    );
    assert_eq!(
        world.cargo_calls(),
        [JUDGE, DEP_SPEC],
        "judge, then exactly cargo update -p; no second judgement"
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
        ["shared 0.2.0"],
        "the fallback stands as cargo wrote it: the foreign edge is re-chosen"
    );
    assert_eq!(
        line["third_party"],
        serde_json::json!([{
            "lock": "Cargo.lock",
            "name": "foreign",
            "version": "0.1.0",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "change": "changed",
        }]),
        "{line}"
    );
    assert_eq!(
        world.cargo_calls(),
        [JUDGE, DEP_SPEC],
        "judge refused the version change, then exactly cargo update -p"
    );
}

/// (d) An unreachable source: today's error, and nothing is written. The
/// fallback is plain `cargo update -p`, so its refusal is the error — there
/// is no second judgement.
#[test]
fn an_unreachable_source_is_todays_error_and_writes_nothing() {
    let world = EdgeWorld::new();
    // `dep` itself is gone: the head question gets no answer and the fallback
    // cannot fetch it either.
    fs::remove_dir_all(world.temp.path().join("git/dep.git")).unwrap();
    let into = world.temp.path().join("resolved-offline");
    let output = world.float_into(&into);
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Dependency float cannot resolve"),
        "{}",
        text(&output)
    );
    assert!(!into.join("Cargo.lock").exists(), "no lock was written");
    assert_eq!(
        world.cargo_calls(),
        [DEP_SPEC],
        "no head answered, so no judge ran; the fallback alone reported the error"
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

/// A repository whose floated check builds a program, runs it and reads `src/a.txt`, and is measured so. The
/// program can use a macro that reads `docs/guide.md` and does not tell the compiler. A stand-in for the compile
/// cache notes every call.
#[cfg(target_os = "linux")]
struct Staged {
    world: World,
}

#[cfg(target_os = "linux")]
impl Staged {
    fn new() -> Self {
        let world = World::new(&["forge.example"]);
        let root = world.temp.path();
        crate::write_program(&root.join("tracer"), crate::proof_watch::TRACER);
        crate::write_program(
            &root.join("cache"),
            "#!/bin/sh\necho \"$*\" >>\"$0.log\"\nexec \"$@\"\n",
        );
        fs::create_dir(root.join("store")).unwrap();
        let staged = Self { world };
        let manifest = staged.world.consumer.join("Cargo.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        staged.write(
            "Cargo.toml",
            &format!("{text}silent = {{ path = \"silent\" }}\n"),
        );
        staged.write(
            "silent/Cargo.toml",
            "[package]\nname = \"silent\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [lib]\nproc-macro = true\npath = \"../src/silent.rs\"\n",
        );
        staged.write(
            "src/silent.rs",
            "#[proc_macro]\npub fn refused(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n\
             let root = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n\
             let guide = std::fs::read(root + \"/docs/guide.md\").unwrap();\n\
             guide.starts_with(b\"refused\").to_string().parse().unwrap()\n}\n",
        );
        staged.write("src/main.rs", "fn main() {}\n");
        staged.write("docs/guide.md", "guide\n");
        staged.write("src/a.txt", "a\n");
        staged.write(".ci/show.sh", "cat src/a.txt >/dev/null\n");
        let locked = Command::new(real_cargo())
            .args(["metadata", "--quiet", "--format-version", "1"])
            .current_dir(&staged.world.consumer)
            .envs(staged.world.environment())
            .output()
            .unwrap();
        assert!(locked.status.success(), "{}", self::text(&locked));
        let manifest =
            "schema = 1\nproject = 'float-fixture'\n\n[checks.show]\nkind = 'commands'\n\
                        commands = [['cargo', 'run', '--quiet'], ['sh', '.ci/show.sh']]\n\
                        cache_tools = [['git', '--version']]\n";
        staged.write(".ci/ccid.toml", manifest);
        staged.commit("to be measured");
        let measured = staged.world.run(&[
            "measure-inputs",
            "--check",
            "show",
            "--no-verify",
            "--strace",
            staged.path("tracer").to_str().unwrap(),
        ]);
        let line = String::from_utf8_lossy(&measured.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|line| line["manifest"].is_string())
            .unwrap_or_else(|| panic!("{}", self::text(&measured)));
        // Only a released ccid's measurement narrows.
        let lines = line["manifest"]
            .as_str()
            .unwrap()
            .replace("\"unversioned\"", &format!("{:?}", "a".repeat(40)));
        staged.write(".ci/ccid.toml", &format!("{manifest}{lines}\n"));
        staged.commit("measured");
        // The lock names another commit than the branch does: the run is staged.
        staged.world.publish("dep", "2");
        staged.empty_folder();
        staged
    }

    fn path(&self, name: &str) -> PathBuf {
        self.world.temp.path().join(name)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.world.consumer.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn commit(&self, message: &str) {
        commit_all(&self.world.consumer, message);
    }

    /// As on a machine that has not built this repository.
    fn empty_folder(&self) {
        fs::remove_dir_all(self.path("target")).unwrap();
        fs::create_dir(self.path("target")).unwrap();
    }

    fn run(&self) -> Output {
        self.world
            .ccid(&["cached", "--repo", ".", "--check", "show"])
            .env("CCID_RESULT_CACHE", self.path("store"))
            .env("RUSTC_WRAPPER", self.path("cache"))
            .env("CI_REPOSITORY_URL", "https://forge.example/org/consumer")
            .env("CI_MIN_AVAILABLE_MB", "1")
            .output()
            .unwrap()
    }

    /// How often the compile cache was called since the last question.
    fn cache_calls(&self) -> usize {
        let log = self.path("cache.log");
        let calls = fs::read_to_string(&log).unwrap_or_default().lines().count();
        let _ = fs::remove_file(log);
        calls
    }
}

/// The scope of the one pass a run recorded.
#[cfg(target_os = "linux")]
fn recorded(output: &Output) -> String {
    let records = events(output, "verdict-record");
    assert_eq!(records.len(), 1, "{}", text(output));
    records[0]["scope"].as_str().unwrap().to_owned()
}

/// Why a run did not narrow.
#[cfg(target_os = "linux")]
fn unproven(output: &Output) -> Vec<String> {
    events(output, "verdict-narrowing")
        .iter()
        .filter_map(|event| Some(event["reason"].as_str()?.to_owned()))
        .collect()
}

/// A run with floated dependencies works in a staged copy. The read-set of its check is proven there: ccid's own
/// steps after the check are not the check's, and a file outside the list is watched there too.
#[cfg(target_os = "linux")]
#[test]
fn a_check_in_the_staged_copy_is_proven_and_watched() {
    let staged = Staged::new();
    let reused = |output: &Output| {
        events(output, "source-freshness")[0]["reused_inputs"]
            .as_u64()
            .unwrap()
    };
    // The proving run gets no compile cache, so an empty folder is filled by an ordinary run, which has it.
    let first = staged.run();
    assert_eq!(recorded(&first), "tree");
    assert_eq!(unproven(&first), ["the build folder is empty"]);
    assert!(staged.cache_calls() > 0);

    staged.write("src/main.rs", "fn main() {} // edited\n");
    staged.commit("a file of the read-set, to be compiled");
    let second = staged.run();
    assert!(!events(&second, "stable-source").is_empty());
    assert_eq!(recorded(&second), "read-set", "{}", text(&second));
    assert_eq!(staged.cache_calls(), 0);

    staged.write("src/a.txt", "a third\n");
    staged.commit("a file of the read-set again");
    let third = staged.run();
    assert_eq!(recorded(&third), "read-set");
    // The proving run before left the times of its files behind, and what it built: nothing is built again.
    assert!(reused(&third) > 0, "{}", text(&third));
    assert!(events(&third, "target-unproven").is_empty());

    staged.write(
        ".ci/show.sh",
        "cat src/a.txt >/dev/null\n! grep -q refused docs/guide.md\n",
    );
    staged.commit("it reads a file outside the list");
    assert_eq!(recorded(&staged.run()), "tree");
    staged.write("docs/guide.md", "refused\n");
    staged.commit("a refused content");
    let refused = staged.run();
    assert!(!refused.status.success(), "{}", text(&refused));
}

/// The compiler makes a program of the placeholder, and Cargo cannot know that it is one. The run on the whole
/// tree works in the same folder and must not get it.
#[cfg(target_os = "linux")]
#[test]
fn the_run_after_a_failed_proof_gets_nothing_that_was_built_for_it() {
    let staged = Staged::new();
    assert_eq!(recorded(&staged.run()), "tree");
    staged.write("src/a.txt", "another\n");
    staged.commit("a file of the read-set");
    assert_eq!(recorded(&staged.run()), "read-set");

    staged.write(
        "src/main.rs",
        "fn main() {\n    assert!(!silent::refused!());\n}\n",
    );
    staged.write("docs/guide.md", "refused\n");
    staged.commit("the program refuses what the guide says");
    let warm = staged.run();
    assert!(!warm.status.success(), "{}", text(&warm));
    assert!(
        unproven(&warm)[0].starts_with("the check opened docs/guide.md"),
        "{}",
        text(&warm)
    );
    staged.empty_folder();
    let empty = staged.run();
    assert!(!empty.status.success(), "{}", text(&empty));
    assert_eq!(unproven(&empty), ["the build folder is empty"]);
}
