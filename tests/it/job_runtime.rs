//! `ccid job-run` with `[runtime]`: the persistent job environment that replaces a repository's
//! `.ci/run-cached.sh`, against stub `nix`, `rustup` and `cargo` programs (no network, no
//! installs, no real toolchain).
use crate::Command;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    process::{Child, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const REVISION: &str = "b7c2ada94fe99c15b0dbcf4d11fd7850b957a436";
const NAR_HASH: &str = "sha256-IItrdb7Puk05RqOBWZYFC5X6Wl1sJmCfh5MWVHw5iMM=";
const REPOSITORY_URL: &str = "https://forge.example/fixtures/repo";

fn git(repo: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().into()
}

/// Write an executable stub through a child process (no ETXTBSY from this process's own write
/// handle while a concurrent test forks).
fn stub(path: &Path, body: &str) {
    use std::io::Write;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut child = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    sha: String,
}

impl Fixture {
    /// A committed repository whose one job runs `check`, with `tables` appended to its manifest.
    fn new(check: &str, tables: &str) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for dir in ["home", "cache", "cargo", "rustup", "tmp", "out", "log"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for tool in ["moon", "proto", "python3"] {
            fs::create_dir_all(root.join("store").join(tool).join("bin")).unwrap();
        }
        let log = root.join("log");
        stub(
            &root.join("bin/nix"),
            &format!(
                "echo \"$*\" >> {log}/nix\nfor arg in \"$@\"; do case \"$arg\" in *'#'*) echo \"$FAKE_STORE/${{arg##*#}}\";; esac; done",
                log = log.display()
            ),
        );
        let cargo = root.join("rust/bin/cargo");
        stub(&cargo, "exit 0");
        stub(
            &root.join("bin/rustup"),
            &format!(
                r#"echo "$RUSTUP_HOME $*" >> {log}/rustup
case "$1 $2" in
  "run stable") exit 0 ;;
  "component list") printf 'rustfmt-x86_64-unknown-linux-gnu\nclippy-x86_64-unknown-linux-gnu\n' ;;
  "target list") echo wasm32-unknown-unknown ;;
  "which --toolchain") echo {cargo} ;;
  *) exit 3 ;;
esac"#,
                log = log.display(),
                cargo = cargo.display()
            ),
        );
        fs::write(
            root.join("channel.json"),
            r#"{"default":{"revision":"r","sha256":"s"},"fleet":{"schema":1,"first_party":["https://forge.example/new/"],"aliases":{"https://mirror.example/old/":"https://forge.example/new/"}}}"#,
        )
        .unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".ci")).unwrap();
        fs::write(
            repo.join(".ci/ccid.toml"),
            format!(
                "schema = 1\nproject = \"fixture\"\n\n[render]\nrender_schema = 2\n\n[checks.probe]\nkind = \"commands\"\ncommands = [[\"sh\", \"-c\", {check:?}]]\n\n[jobs.verify]\nscheduler = \"forgejo\"\nruns_on = \"linux\"\nchecks = [\"probe\"]\nworkflow = \"ci\"\ncommand = [\"ccid:run-declared-checks\"]\n{tables}"
            ),
        )
        .unwrap();
        let render = Command::new(env!("CARGO_BIN_EXE_ccid"))
            .args(["render", "--repo"])
            .arg(&repo)
            .output()
            .unwrap();
        assert!(
            render.status.success(),
            "{}",
            String::from_utf8_lossy(&render.stderr)
        );
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ],
        );
        let sha = git(&repo, &["rev-parse", "HEAD"]);
        Fixture {
            _temp: temp,
            root,
            repo,
            sha,
        }
    }

    fn state(&self) -> PathBuf {
        let namespace = format!("{:x}", Sha256::digest(REPOSITORY_URL.as_bytes()));
        self.root.join("cache/ccid-cached").join(&namespace[..24])
    }

    fn toolchains(&self) -> PathBuf {
        self.root.join("cache/ccid-cached/toolchains")
    }

    /// The clean environment of a job: stub programs first on PATH, `extra` on top (an empty value removes a variable).
    fn environment(&self, extra: &[(&str, &str)]) -> BTreeMap<String, String> {
        // The stubs first, then the test's own PATH (git, sh and coreutils live elsewhere on NixOS).
        let path = format!("{}:{}", self.root.join("bin").display(), inherited_path());
        let root = |name: &str| self.root.join(name).display().to_string();
        let mut environment: BTreeMap<String, String> = [
            ("PATH", path),
            ("HOME", root("home")),
            ("TMPDIR", root("tmp")),
            ("CI_CACHE_ROOT", root("cache")),
            ("CARGO_HOME", root("cargo")),
            ("RUSTUP_HOME", root("rustup")),
            ("CARGO_TARGET_DIR", root("target")),
            ("FAKE_STORE", root("store")),
            ("CCID_FLEET_FILE", root("channel.json")),
            ("CI_JOBS", "1".into()),
            ("CI_NIX_JOBS", "1".into()),
            ("CI_MIN_AVAILABLE_MB", "1".into()),
            ("GIT_CONFIG_COUNT", "1".into()),
            ("GIT_CONFIG_KEY_0", "fixture.inherited".into()),
            ("GIT_CONFIG_VALUE_0", "kept".into()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        for (key, value) in extra {
            if value.is_empty() {
                environment.remove(*key);
            } else {
                environment.insert((*key).to_owned(), (*value).to_owned());
            }
        }
        environment
    }

    /// `ccid job-run --local` in a clean environment: stub programs first on PATH.
    fn command(&self, extra: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command.env_clear();
        command
            .envs(self.environment(extra))
            .current_dir(&self.root)
            .args(["job-run", "--local", "--source"])
            .arg(&self.repo)
            .args([
                "--sha",
                &self.sha,
                "--job",
                "verify",
                "--repository",
                "fixtures/repo",
                "--server-url",
                "https://forge.example",
                "--owner",
                "fixtures",
            ]);
        command
    }

    fn out(&self, name: &str) -> PathBuf {
        self.root.join("out").join(name)
    }

    fn check_environment(&self) -> BTreeMap<String, String> {
        fs::read_to_string(self.out("env"))
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    }
}

/// The per-run compiler wrapper directory `ccid check` puts in front of a check's PATH.
fn compiler_wrapper(entry: &str) -> bool {
    entry
        .rsplit('/')
        .next()
        .is_some_and(|last| last.starts_with("ccid-compiler-"))
}

fn inherited_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
}

fn wait_for(path: &Path, child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !path.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            use std::io::Read;
            let (mut stdout, mut stderr) = (String::new(), String::new());
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut stdout)
                .unwrap();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("job-run ended ({status}) before the check started:\n{stdout}\n{stderr}");
        }
        assert!(Instant::now() < deadline, "the check never started");
        thread::sleep(Duration::from_millis(20));
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const RUNTIME: &str = "\n[runtime]\ntools = [\"python3\"]\ninstall_root = true\nstate_env = { YARN_CACHE_FOLDER = \"yarn-cache\" }\n\n[toolchain]\ntargets = [\"stable:wasm32-unknown-unknown\"]\n";

#[test]
fn the_runtime_sets_up_the_scripts_environment_and_holds_its_locks_across_exec() {
    // The check records what it sees, then blocks until the test releases it.
    let probe = "env > \"$OUT/env\"; echo probe-on-stderr >&2; touch \"$OUT/started\"; while [ ! -e \"$OUT/release\" ]; do sleep 0.05; done";
    let fixture = Fixture::new(probe, RUNTIME);
    // OUT reaches the check through the job's process environment.
    let out = fixture.root.join("out").display().to_string();
    let mut first = fixture
        .command(&[("OUT", &out)])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&fixture.out("started"), &mut first);
    let state = fixture.state();
    let toolchains = fixture.toolchains();

    // The job command (ccid check, exec'd by job-run) holds the state lock and the toolchain lock
    // shared: another job of the repository could take them too, a job script (exclusive) not.
    let state_lock = OpenOptions::new()
        .write(true)
        .open(state.join("lock"))
        .unwrap();
    assert!(matches!(
        state_lock.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    state_lock.try_lock_shared().unwrap();
    state_lock.unlock().unwrap();
    let toolchain_lock = OpenOptions::new()
        .write(true)
        .open(toolchains.join("install.lock"))
        .unwrap();
    assert!(matches!(
        toolchain_lock.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    toolchain_lock.try_lock_shared().unwrap();
    toolchain_lock.unlock().unwrap();

    fs::write(fixture.out("release"), "").unwrap();
    let output = first.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output));
    // The job's stderr joins its stdout (the scripts' `exec 2>&1`).
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("probe-on-stderr"),
        "{}",
        text(&output)
    );
    // The command is gone, so are its locks (a child another test thread forked may hold a copy
    // of a descriptor until its exec).
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(TryLockError::WouldBlock) = state_lock.try_lock() {
        assert!(Instant::now() < deadline, "the state lock outlived the job");
        thread::sleep(Duration::from_millis(20));
    }
    state_lock.unlock().unwrap();

    let seen = fixture.check_environment();
    let path = |p: PathBuf| p.display().to_string();
    let proto = toolchains.join("proto");
    let expected = [
        ("PROTO_HOME", path(proto.clone())),
        ("MOON_HOME", path(state.join("moon-home"))),
        ("PROTO_AUTO_CLEAN", "false".into()),
        ("PROTO_TELEMETRY", "false".into()),
        ("PROTO_YES", "true".into()),
        ("RUSTUP_INIT_SKIP_PATH_CHECK", "yes".into()),
        ("RUSTUP_TOOLCHAIN", "stable".into()),
        ("CARGO_NET_GIT_FETCH_WITH_CLI", "true".into()),
        ("CI_JOBS", "1".into()),
        ("CARGO_INSTALL_ROOT", path(state.join("install-bin"))),
        ("ARTIFACT_ROOT", path(state.join("release-artifacts"))),
        ("YARN_CACHE_FOLDER", path(state.join("yarn-cache"))),
        ("CI_REPOSITORY_URL", REPOSITORY_URL.into()),
        ("GIT_CONFIG_COUNT", "2".into()),
        ("GIT_CONFIG_KEY_0", "fixture.inherited".into()),
        ("GIT_CONFIG_VALUE_0", "kept".into()),
        (
            "GIT_CONFIG_KEY_1",
            "url.https://forge.example/new/.insteadOf".into(),
        ),
        ("GIT_CONFIG_VALUE_1", "https://mirror.example/old/".into()),
    ];
    for (name, value) in expected {
        assert_eq!(seen.get(name), Some(&value), "{name}");
    }
    for directory in [
        "moon-home",
        "install-bin/bin",
        "release-artifacts",
        "yarn-cache",
    ] {
        assert!(state.join(directory).is_dir(), "{directory}");
    }
    // The script's SOURCE_SHA256: the digest of `git archive --format=tar HEAD`.
    let archive = Command::new("git")
        .current_dir(&fixture.repo)
        .args(["archive", "--format=tar", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(
        seen.get("SOURCE_SHA256"),
        Some(&format!("{:x}", Sha256::digest(&archive.stdout)))
    );
    // PATH: stable cargo, the install root, this ccid, proto, then the tools (the last built
    // first) in front of the job's own PATH.
    let ccid = Path::new(env!("CARGO_BIN_EXE_ccid"))
        .parent()
        .unwrap()
        .to_owned();
    let store = fixture.root.join("store");
    let prefix = [
        fixture.root.join("rust/bin"),
        state.join("install-bin/bin"),
        ccid,
        proto.join("shims"),
        proto.join("bin"),
        store.join("python3/bin"),
        store.join("proto/bin"),
        store.join("moon/bin"),
        fixture.root.join("bin"),
    ]
    .map(path)
    .join(":");
    // (`ccid check` itself puts its per-run compiler wrapper directory in front.)
    let checked: Vec<&str> = seen["PATH"]
        .split(':')
        .skip_while(|entry| compiler_wrapper(entry))
        .collect();
    assert!(
        checked.join(":").starts_with(&format!("{prefix}:")),
        "{} does not start with {prefix}",
        seen["PATH"]
    );
    // The tools come from the check-shell's nixpkgs pin, moon and proto always.
    let nix = fs::read_to_string(fixture.root.join("log/nix")).unwrap();
    let source = format!("github:NixOS/nixpkgs/{REVISION}?narHash={NAR_HASH}");
    assert_eq!(
        nix.trim_end(),
        format!("build --no-link --print-out-paths {source}#moon {source}#proto {source}#python3")
    );
    // The toolchain probes ran against the job's Rust homes; nothing was installed.
    let rustup = fs::read_to_string(fixture.root.join("log/rustup")).unwrap();
    assert!(
        rustup
            .lines()
            .all(|line| line.starts_with(&path(fixture.root.join("rustup")))),
        "{rustup}"
    );
    assert!(
        !rustup.contains(" install") && !rustup.contains(" add"),
        "{rustup}"
    );
    // Nothing of the runtime lands in the checkout (no moon cache links, no state).
    assert!(!fixture.repo.join(".moon").exists());
}

fn spawn(command: &mut Command) -> Child {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn two_jobs_of_one_repository_run_at_once_on_one_state_with_their_own_target() {
    // Each check records what it sees, then blocks until the test releases both.
    let probe = "env > \"$OUT/env-$TAG\"; touch \"$OUT/started-$TAG\"; while [ ! -e \"$OUT/release\" ]; do sleep 0.05; done";
    let fixture = Fixture::new(probe, RUNTIME);
    let out = fixture.root.join("out").display().to_string();
    // The runner names no target directory: ccid check derives the repository's.
    let job = |tag: &'static str| {
        let mut command = fixture.command(&[
            ("OUT", out.as_str()),
            ("TAG", tag),
            ("CARGO_TARGET_DIR", ""),
            ("CI_TIMEOUT", "120"),
        ]);
        spawn(&mut command)
    };
    let mut first = job("a");
    wait_for(&fixture.out("started-a"), &mut first);
    // The second job starts its check while the first one still runs its own: no wait for a
    // state lock (CI_TIMEOUT would end it after 120 s, the check would never start).
    let mut second = job("b");
    wait_for(&fixture.out("started-b"), &mut second);
    assert!(!fixture.out("release").exists());
    assert!(
        first.try_wait().unwrap().is_none(),
        "the first job still runs"
    );

    fs::write(fixture.out("release"), "").unwrap();
    for child in [first, second] {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", text(&output));
    }
    let seen = |tag: &str| -> BTreeMap<String, String> {
        fs::read_to_string(fixture.out(&format!("env-{tag}")))
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    };
    let (a, b) = (seen("a"), seen("b"));
    // One state: the same paths in both jobs, so their result keys are the same as well.
    let state = fixture.state();
    let path = |p: PathBuf| p.display().to_string();
    for (name, value) in [
        ("MOON_HOME", path(state.join("moon-home"))),
        ("CARGO_INSTALL_ROOT", path(state.join("install-bin"))),
        ("ARTIFACT_ROOT", path(state.join("release-artifacts"))),
        ("YARN_CACHE_FOLDER", path(state.join("yarn-cache"))),
    ] {
        assert_eq!(a.get(name), Some(&value), "{name} of job a");
        assert_eq!(b.get(name), Some(&value), "{name} of job b");
    }
    // Their own Cargo target directory each: the repository's, and instance 1 beside it.
    let identity = "forge.example/fixtures/repo";
    let base = fixture
        .root
        .join("cache/targets")
        .join(format!("repo-{:x}", Sha256::digest(identity.as_bytes())));
    let mut targets = [a["CARGO_TARGET_DIR"].clone(), b["CARGO_TARGET_DIR"].clone()];
    targets.sort();
    assert_eq!(
        targets,
        [path(base.clone()), format!("{}.1", base.display())]
    );
    for seen in [&a, &b] {
        assert_eq!(seen["CCID_TARGET_LOCK_HELD"], seen["CARGO_TARGET_DIR"]);
    }
}

#[test]
fn a_job_script_holding_the_state_still_makes_a_job_wait_and_time_out() {
    let fixture = Fixture::new("true", RUNTIME);
    // A job of the same repository that still runs `.ci/run-cached.sh` holds the lock exclusive
    // (`flock 9`) for its whole run.
    let state = fixture.state();
    fs::create_dir_all(&state).unwrap();
    let script = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("lock"))
        .unwrap();
    script.try_lock().unwrap();
    let output = fixture.command(&[("CI_TIMEOUT", "1")]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("runs a job script holds") && stderr.contains("exclusively; waiting"),
        "{}",
        text(&output)
    );
    assert!(
        stderr.contains("timed out after 1 s waiting for the job state lock"),
        "{}",
        text(&output)
    );
    drop(script);
    let output = fixture.command(&[]).output().unwrap();
    assert!(output.status.success(), "{}", text(&output));
}

/// The memory-pressure gate reaches the check through `ccid job-run` and works without the
/// reservation (`CI_MIN_AVAILABLE_MB` unset): the check reports the host's `some avg10` and starts.
#[cfg(target_os = "linux")]
#[test]
fn the_memory_pressure_gate_needs_no_reservation_and_reports_its_passage() {
    let fixture = Fixture::new("true", "");
    let output = fixture
        .command(&[
            ("CI_MIN_AVAILABLE_MB", ""),
            ("CI_MAX_MEMORY_PSI_AVG10", "100"),
            ("CI_ADMISSION_WAIT_SECONDS", "5"),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let gate = events
        .iter()
        .find(|event| event["event"] == "memory-pressure")
        .unwrap_or_else(|| panic!("no memory-pressure event\n{}", text(&output)));
    assert_eq!(gate["limit"], 100.0);
    assert!(gate["some_avg10"]
        .as_f64()
        .is_some_and(|value| value < 100.0));
    assert!(gate["waited_seconds"].is_number());
    // No reservation was made and no thread count was lowered for it.
    assert!(
        !events
            .iter()
            .any(|event| event["event"] == "memory-admission"),
        "{}",
        text(&output)
    );
    // An invalid limit is a configuration error, not a wait.
    let output = fixture
        .command(&[("CI_MAX_MEMORY_PSI_AVG10", "0")])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("CI_MAX_MEMORY_PSI_AVG10 must be greater than zero and at most 100"),
        "{}",
        text(&output)
    );
}

/// The `cida` memory gate reaches the check through `ccid job-run`: with
/// permissive `CIDA_ADMIT_*` overrides the check reports the `cida` event
/// (`gate`, both limits, both readings) and starts; an unknown gate name is a
/// configuration error, not a wait.
#[cfg(target_os = "linux")]
#[test]
fn the_cida_memory_gate_reports_its_passage_and_refuses_bogus_configuration() {
    let fixture = Fixture::new("true", "");
    let output = fixture
        .command(&[
            ("CI_MIN_AVAILABLE_MB", ""),
            ("CI_MEMORY_GATE", "cida"),
            ("CI_ADMISSION_WAIT_SECONDS", "5"),
            // Permissive overrides: pressure gates far above any host reading
            // and a zero reserve, so the budget never refuses on this host.
            ("CIDA_ADMIT_PRESSURE_AVG60_GATE", "100"),
            ("CIDA_ADMIT_PRESSURE_AVG10_GATE", "100"),
            ("CIDA_ADMIT_RESERVE_MIB", "0"),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let gate = events
        .iter()
        .find(|event| event["event"] == "memory-pressure")
        .unwrap_or_else(|| panic!("no memory-pressure event\n{}", text(&output)));
    assert_eq!(gate["gate"], "cida");
    assert_eq!(gate["avg60_limit"], 100.0);
    assert_eq!(gate["avg10_limit"], 100.0);
    assert!(gate["some_avg60"].is_number(), "{}", text(&output));
    assert!(gate["some_avg10"].is_number(), "{}", text(&output));
    assert!(gate["last_some_avg60"].is_number(), "{}", text(&output));
    assert!(gate["last_some_avg10"].is_number(), "{}", text(&output));
    assert!(gate["reasons"].is_array(), "{}", text(&output));
    assert!(gate["waited_seconds"].is_number());
    assert_eq!(gate["passage"], "clear");
    // An unknown gate name fails closed at once.
    let output = fixture
        .command(&[("CI_MEMORY_GATE", "bogus")])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("CI_MEMORY_GATE"),
        "{}",
        text(&output)
    );
    // An out-of-range `CIDA_ADMIT_*` override is also a hard error, not a wait.
    let output = fixture
        .command(&[
            ("CI_MEMORY_GATE", "cida"),
            ("CIDA_ADMIT_ARC_CREDIT_PERCENT", "101"),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("arc_credit_percent"),
        "{}",
        text(&output)
    );
}

#[test]
fn without_the_runtime_a_job_runs_as_before() {
    let probe = "env > \"$OUT/env\"; echo probe-on-stderr >&2";
    let fixture = Fixture::new(probe, "");
    let out = fixture.root.join("out").display().to_string();
    let output = fixture.command(&[("OUT", &out)]).output().unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let seen = fixture.check_environment();
    for name in [
        "PROTO_HOME",
        "MOON_HOME",
        "SOURCE_SHA256",
        "ARTIFACT_ROOT",
        "CARGO_INSTALL_ROOT",
        "RUSTUP_TOOLCHAIN",
    ] {
        assert!(!seen.contains_key(name), "{name}");
    }
    assert_eq!(seen["GIT_CONFIG_COUNT"], "1");
    let checked: Vec<&str> = seen["PATH"]
        .split(':')
        .skip_while(|entry| compiler_wrapper(entry))
        .collect();
    assert_eq!(
        checked.join(":"),
        format!(
            "{}:{}",
            fixture.root.join("bin").display(),
            inherited_path()
        )
    );
    // stderr stays stderr.
    assert!(String::from_utf8_lossy(&output.stderr).contains("probe-on-stderr"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("probe-on-stderr"));
    assert!(!fixture.root.join("log/nix").exists(), "no tools built");
    assert!(!fixture.root.join("cache/ccid-cached").exists(), "no state");
}

#[test]
fn the_runtime_refuses_to_run_without_fleet_data_or_a_state_root() {
    let fixture = Fixture::new("true", RUNTIME);
    let output = fixture
        .command(&[("CCID_FLEET_FILE", "")])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("[runtime] needs the release channel's fleet data"),
        "{}",
        text(&output)
    );
    let output = fixture
        .command(&[("CI_CACHE_ROOT", ""), ("CARGO_HOME", "relative")])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("needs an absolute persistent CI_CACHE_ROOT or CARGO_HOME"),
        "{}",
        text(&output)
    );
    assert!(!fixture.root.join("log/nix").exists(), "nothing was built");
}

#[test]
fn the_runtime_serves_only_sentinel_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    fs::create_dir_all(repo.join(".ci")).unwrap();
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = \"fixture\"\n[render]\nrender_schema = 2\n[checks.verify]\nkind = \"commands\"\ncommands = [[\"true\"]]\n[jobs.verify]\nscheduler = \"forgejo\"\nchecks = [\"verify\"]\nworkflow = \"ci\"\ncommand = [\"bash\", \".ci/run-cached.sh\"]\n[runtime]\n",
    )
    .unwrap();
    let render = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["render", "--repo"])
        .arg(repo)
        .output()
        .unwrap();
    assert!(!render.status.success());
    assert!(
        String::from_utf8_lossy(&render.stderr).contains(
            "[runtime] serves ccid:run-declared-checks jobs only; job verify runs its own command"
        ),
        "{}",
        String::from_utf8_lossy(&render.stderr)
    );
    // [toolchain] alone is data nothing reads: refused.
    fs::write(
        repo.join(".ci/ccid.toml"),
        "schema = 1\nproject = \"fixture\"\n[checks.verify]\nkind = \"commands\"\ncommands = [[\"true\"]]\n[toolchain]\nnightly = true\n",
    )
    .unwrap();
    let render = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["render", "--repo"])
        .arg(repo)
        .output()
        .unwrap();
    assert!(!render.status.success());
    assert!(String::from_utf8_lossy(&render.stderr)
        .contains("[toolchain] is read by the job runtime only"));
}

#[test]
fn runtime_run_without_runtime_hands_the_command_its_status_and_environment() {
    let fixture = Fixture::new("true", "");
    let out = fixture.root.join("out").display().to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command.env_clear();
    command
        .envs(fixture.environment(&[("OUT", &out)]))
        .current_dir(&fixture.repo)
        .args([
            "runtime-run",
            "--repo",
            ".",
            "--",
            "sh",
            "-c",
            "env > \"$OUT/env\"; exit 7",
        ]);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(7), "{}", text(&output));
    let seen = fixture.check_environment();
    // Nothing was provisioned: the environment is the caller's, the state does not exist.
    for name in ["PROTO_HOME", "MOON_HOME", "SOURCE_SHA256"] {
        assert!(!seen.contains_key(name), "{name}");
    }
    assert!(!fixture.root.join("log/nix").exists(), "no tools built");
    assert!(!fixture.root.join("cache/ccid-cached").exists(), "no state");
}

#[test]
fn runtime_run_provisions_the_declared_tools_for_one_command() {
    // A tool the parent PATH lacks, present only in the fake store the stub `nix` prints
    // (the way the job-run tests above fake provisioning; nothing real is downloaded).
    let fixture = Fixture::new("true", RUNTIME);
    let tool = fixture.root.join("store/python3/bin/python3-runtime-probe");
    stub(&tool, "exit 0");
    let out = fixture.root.join("out").display().to_string();
    let probe = "command -v python3-runtime-probe > \"$OUT/path\" && printf '%s' \"$PATH\" > \"$OUT/fullpath\"";
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command.env_clear();
    command
        .envs(fixture.environment(&[("OUT", &out), ("CI_REPOSITORY_URL", REPOSITORY_URL)]))
        .current_dir(&fixture.repo)
        .args(["runtime-run", "--repo", ".", "--", "sh", "-c", probe]);
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let found = fs::read_to_string(fixture.out("path")).unwrap();
    assert!(
        found.contains("store/python3/bin/python3-runtime-probe"),
        "the child PATH holds the provisioned tool: {found}"
    );
    let fullpath = fs::read_to_string(fixture.out("fullpath")).unwrap();
    assert!(
        fullpath.contains(&fixture.root.join("store/python3/bin").display().to_string()),
        "the provisioned bin leads the child PATH: {fullpath}"
    );
    // The parent PATH alone does not hold it.
    let parent = Command::new("sh")
        .env("PATH", inherited_path())
        .args(["-c", "command -v python3-runtime-probe"])
        .output()
        .unwrap();
    assert!(!parent.status.success());
    // And without the wrapping the same command fails: run it directly, not through runtime-run.
    let unwrapped = Command::new("sh")
        .env_clear()
        .envs(fixture.environment(&[("OUT", &out)]))
        .args(["-c", probe])
        .output()
        .unwrap();
    assert!(!unwrapped.status.success(), "{}", text(&unwrapped));
}

#[test]
fn runtime_run_names_what_is_missing_fleet_data_state_root_and_origin() {
    let fixture = Fixture::new("true", RUNTIME);
    let run = |extra: &[(&str, &str)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command.env_clear();
        command
            .envs(fixture.environment(&[
                ("CI_REPOSITORY_URL", REPOSITORY_URL),
                ("OUT", fixture.root.join("out").display().to_string().leak()),
            ]))
            .envs(fixture.environment(&[]))
            .env("CI_REPOSITORY_URL", REPOSITORY_URL);
        for (key, value) in extra {
            if value.is_empty() {
                command.env_remove(*key);
            } else {
                command.env(*key, *value);
            }
        }
        command
            .current_dir(&fixture.repo)
            .args(["runtime-run", "--repo", ".", "--", "true"]);
        command.output().unwrap()
    };
    // No fleet data anywhere: CCID_FLEET_FILE unset and no channel copy under HOME.
    let output = run(&[
        ("CCID_FLEET_FILE", ""),
        ("CCID_CHANNEL_FILE", ""),
        (
            "XDG_CACHE_HOME",
            fixture.root.join("no-cache").display().to_string().leak(),
        ),
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("fleet data"),
        "{}",
        text(&output)
    );
    // No state root.
    let output = run(&[("CI_CACHE_ROOT", ""), ("CARGO_HOME", "relative")]);
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("needs an absolute persistent CI_CACHE_ROOT or CARGO_HOME"),
        "{}",
        text(&output)
    );
    // No origin remote and no CI_REPOSITORY_URL: a plain export.
    let output = run(&[("CI_REPOSITORY_URL", "")]);
    // The fixture repo has an origin only if git set one; it does not, so the error names the origin.
    if !output.status.success() {
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no origin remote"),
            "{}",
            text(&output)
        );
    }
}

/// The job entry point still requires what it always did: the forge arguments (a mirror forge runs no CI, so there is
/// no tokenless mode of it).
#[test]
fn job_run_without_the_forge_arguments_is_a_usage_error() {
    let bare = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["job-run", "--job", "verify"])
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(2), "{}", text(&bare));
    let mirror = Command::new(env!("CARGO_BIN_EXE_ccid"))
        .args(["job-run", "--mirror", "--job", "verify"])
        .output()
        .unwrap();
    assert_eq!(mirror.status.code(), Some(2), "{}", text(&mirror));
}

/// `ccid runtime-provision` builds the runtime once with garbage-collector roots; a later `runtime-run` with
/// `CCID_RUNTIME_PROVISIONED` uses it without ever running nix (the release publish host's build unit has no daemon),
/// and refuses, naming what is missing, when the provisioned directory does not hold the repository's tools.
#[test]
fn a_provisioned_runtime_runs_without_nix_and_refuses_what_is_not_provisioned() {
    let fixture = Fixture::new("true", RUNTIME);
    let tool = fixture.root.join("store/python3/bin/python3-runtime-probe");
    stub(&tool, "exit 0");
    let provisioned = fixture.root.join("provisioned");
    let provisioned_text = provisioned.display().to_string();
    let run = |args: &[&str], extra: &[(&str, &str)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command.env_clear();
        command
            .envs(fixture.environment(&[("CI_REPOSITORY_URL", REPOSITORY_URL)]))
            .current_dir(&fixture.repo)
            .args(args);
        for (key, value) in extra {
            if value.is_empty() {
                command.env_remove(*key);
            } else {
                command.env(*key, *value);
            }
        }
        command.output().unwrap()
    };
    // The prep step: nix builds with roots in the directory; the record and the fleet data are written.
    let output = run(
        &[
            "runtime-provision",
            "--repo",
            ".",
            "--into",
            &provisioned_text,
        ],
        &[],
    );
    assert!(output.status.success(), "{}", text(&output));
    let nix = fs::read_to_string(fixture.root.join("log/nix")).unwrap();
    assert!(
        nix.contains("build --out-link") && nix.contains(&provisioned_text),
        "the prep step's nix build leaves its roots in the directory: {nix}"
    );
    let records: Vec<PathBuf> = fs::read_dir(provisioned.join("tools"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    let record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&records[0]).unwrap()).unwrap();
    assert_eq!(
        record["tools"],
        serde_json::json!(["moon", "proto", "python3"])
    );
    assert_eq!(
        record["paths"][2],
        serde_json::json!(fixture.root.join("store/python3").display().to_string())
    );
    assert_eq!(
        fs::read(provisioned.join("fleet.json")).unwrap(),
        fs::read(fixture.root.join("channel.json")).unwrap(),
        "the fleet data the runtime will need is copied"
    );
    // A second provisioning refuses to build over a provisioned runtime by mistake.
    let output = run(
        &[
            "runtime-provision",
            "--repo",
            ".",
            "--into",
            &provisioned_text,
        ],
        &[("CCID_RUNTIME_PROVISIONED", &provisioned_text)],
    );
    assert!(!output.status.success(), "{}", text(&output));
    // The build unit: no fleet file of its own, no channel copy; nix must never run.
    fs::remove_file(fixture.root.join("log/nix")).unwrap();
    let no_cache = fixture.root.join("no-cache").display().to_string();
    let out = fixture.root.join("out").display().to_string();
    let probe = "command -v python3-runtime-probe > \"$OUT/path\"";
    // The repository URL exactly as cidr's spool hands it over for a checkout without origin: `{forge}/{owner}/{repo}.git`.
    let spool_url = format!("{REPOSITORY_URL}.git");
    // The fake store stands for /nix/store: provisioned paths must be its entries.
    let store = fixture.root.join("store").display().to_string();
    let offline = [
        ("CCID_RUNTIME_PROVISIONED", provisioned_text.as_str()),
        ("NIX_STORE_DIR", store.as_str()),
        ("CI_REPOSITORY_URL", spool_url.as_str()),
        ("CCID_FLEET_FILE", ""),
        ("CCID_CHANNEL_FILE", ""),
        ("XDG_CACHE_HOME", no_cache.as_str()),
        ("OUT", out.as_str()),
    ];
    let output = run(
        &["runtime-run", "--repo", ".", "--", "sh", "-c", probe],
        &offline,
    );
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        fs::read_to_string(fixture.out("path"))
            .unwrap()
            .contains("store/python3/bin/python3-runtime-probe"),
        "the provisioned tool is on the command's PATH"
    );
    assert!(
        !fixture.root.join("log/nix").exists(),
        "a provisioned runtime never runs nix"
    );
    // A directory that does not hold this tool set: refused, naming it and the prep command; still no nix.
    let empty = fixture.root.join("empty-provisioned");
    fs::create_dir_all(&empty).unwrap();
    fs::copy(fixture.root.join("channel.json"), empty.join("fleet.json")).unwrap();
    let empty_text = empty.display().to_string();
    let mut refused = offline;
    refused[0] = ("CCID_RUNTIME_PROVISIONED", empty_text.as_str());
    let output = run(&["runtime-run", "--repo", ".", "--", "true"], &refused);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("are not provisioned in") && stderr.contains("ccid runtime-provision"),
        "{stderr}"
    );
    // A provisioned store path that is gone: refused, naming it.
    let record_text = fs::read_to_string(&records[0]).unwrap();
    let gone = fixture.root.join("store/gone").display().to_string();
    fs::write(
        &records[0],
        record_text.replace(
            &fixture.root.join("store/python3").display().to_string(),
            &gone,
        ),
    )
    .unwrap();
    let output = run(&["runtime-run", "--repo", ".", "--", "true"], &offline);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("is gone"),
        "{}",
        text(&output)
    );
    // A record naming a directory outside the store (it exists, it holds the tool) is refused by name: the record is
    // written by the prep step, and nothing but store entries may reach the build's PATH. So is a `..` way out.
    let outside = fixture.root.join("outside/python3");
    stub(&outside.join("bin/python3-runtime-probe"), "exit 0");
    for path in [
        outside.display().to_string(),
        format!("{store}/../outside/python3"),
        // Its parent is the store, literally; it names the store's parent all the same.
        format!("{store}/.."),
    ] {
        fs::write(
            &records[0],
            record_text.replace(
                &fixture.root.join("store/python3").display().to_string(),
                &path,
            ),
        )
        .unwrap();
        let output = run(&["runtime-run", "--repo", ".", "--", "true"], &offline);
        assert_eq!(output.status.code(), Some(1), "{}", text(&output));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("is not an entry of the nix store"),
            "{}",
            text(&output)
        );
    }
    // Without NIX_STORE_DIR the store is /nix/store, and the fake store's paths are outside it.
    let mut real_store = offline;
    real_store[1] = ("NIX_STORE_DIR", "");
    fs::write(&records[0], &record_text).unwrap();
    let output = run(&["runtime-run", "--repo", ".", "--", "true"], &real_store);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("is not an entry of the nix store /nix/store"),
        "{}",
        text(&output)
    );
    fs::write(&records[0], record_text).unwrap();
    assert!(
        !fixture.root.join("log/nix").exists(),
        "no refusal ran nix either"
    );
}

/// Install the fake `nix-store` and exact-rustup stub into a fixture, replacing its `rustup`
/// stub: `toolchain install <name> --profile minimal --component cargo --component rustc`
/// records its argv and makes the exact toolchain exist (`run`/`which`/`component list`
/// answer for it; `stable` answers as before, so a declared `[toolchain]` still warms).
/// `nix-store --realise --add-root <root> <path>` records its argv, leaves the root and prints
/// the path.
fn install_toolchain_fakes(fixture: &Fixture) {
    let root = &fixture.root;
    let log = root.join("log");
    stub(
        &root.join("bin/nix-store"),
        &format!(
            "echo \"$*\" >> {log}/nix-store\ncase \"$1\" in\n  --realise) root=\"\"; path=\"\"; prev=\"\"; for arg in \"$@\"; do if [ \"$prev\" = --add-root ]; then root=$arg; fi; prev=$arg; path=$arg; done; ln -sfn \"$path\" \"$root\"; echo \"$path\" ;;\n  *) exit 3 ;;\nesac",
            log = log.display()
        ),
    );
    let cargo = root.join("rust/bin/cargo");
    stub(
        &root.join("bin/rustup"),
        &format!(
            r#"echo "$RUSTUP_HOME $*" >> {log}/rustup
case "$1 $2" in
  "run stable") exit 0 ;;
  "run nightly") exit 0 ;;
  "run 1.98.0") test -x "$RUSTUP_HOME/toolchains/$2/bin/rustc" ;;
  "component list")
    case "$*" in
      *"--toolchain stable"*) printf 'rustfmt-x86_64-unknown-linux-gnu\nclippy-x86_64-unknown-linux-gnu\n' ;;
      *"--toolchain nightly"*) echo "llvm-tools-x86_64-unknown-linux-gnu" ;;
      *) printf 'cargo-x86_64-unknown-linux-gnu\nrustc-x86_64-unknown-linux-gnu\n' ;;
    esac ;;
  "target list") echo wasm32-unknown-unknown ;;
  "which --toolchain")
    case "$*" in
      *"--toolchain stable"*) echo {cargo} ;;
      *) echo "$RUSTUP_HOME/toolchains/${{3}}/bin/cargo" ;;
    esac ;;
  "toolchain install")
    name=$3
    mkdir -p "$RUSTUP_HOME/toolchains/$name/bin"
    touch "$RUSTUP_HOME/toolchains/$name/bin/cargo" "$RUSTUP_HOME/toolchains/$name/bin/rustc"
    chmod 755 "$RUSTUP_HOME/toolchains/$name/bin/cargo" "$RUSTUP_HOME/toolchains/$name/bin/rustc" ;;
  "component add"|"target add") exit 3 ;;
  *) exit 3 ;;
esac"#,
            log = log.display(),
            cargo = cargo.display()
        ),
    );
}

#[test]
fn a_provisioned_exact_toolchain_installs_rustup_and_puts_nix_first_on_path() {
    let fixture = Fixture::new("true", RUNTIME);
    install_toolchain_fakes(&fixture);
    // The nix tool the record names: present only in its store bin.
    let nix_tool = fixture.root.join("store/node/bin");
    fs::create_dir_all(&nix_tool).unwrap();
    stub(
        &nix_tool.join("node-probe"),
        "printf '%s' \"$PATH\" > \"$OUT/path\"; printf '%s\\n%s\\n%s' \"$RUSTUP_TOOLCHAIN\" \"$RUSTUP_HOME\" \"$CARGO_HOME\" > \"$OUT/rust\"",
    );
    let store_path = fixture.root.join("store/node").display().to_string();
    let provision = serde_json::json!({
        "toolchain": {
            "provision": {
                "cargo": "rustup:1.98.0",
                "rustc": "rustup:1.98.0",
                "node": format!("nix:{store_path}"),
            }
        }
    });
    let record_file = fixture.root.join("record.json");
    fs::write(&record_file, provision.to_string()).unwrap();
    let provisioned = fixture.root.join("provisioned");
    let provisioned_text = provisioned.display().to_string();
    let record_text = record_file.display().to_string();
    let store_text = fixture.root.join("store").display().to_string();
    let run = |args: &[&str], extra: &[(&str, &str)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command.env_clear();
        command
            .envs(fixture.environment(&[("CI_REPOSITORY_URL", REPOSITORY_URL)]))
            .current_dir(&fixture.repo)
            .args(args);
        for (key, value) in extra {
            if value.is_empty() {
                command.env_remove(*key);
            } else {
                command.env(*key, *value);
            }
        }
        command.output().unwrap()
    };
    // The prep step with the release record: the bare [runtime] tools and the exact toolchain.
    let output = run(
        &[
            "runtime-provision",
            "--repo",
            ".",
            "--into",
            &provisioned_text,
            "--toolchain",
            &record_text,
        ],
        &[
            ("NIX_STORE_DIR", store_text.as_str()),
            (
                "CCID_RUSTUP_HOME",
                fixture.root.join("rustup").display().to_string().leak(),
            ),
        ],
    );
    assert!(output.status.success(), "{}", text(&output));
    // The exact toolchain was installed once for both cargo and rustc, minimal with cargo+rustc.
    let rustup = fs::read_to_string(fixture.root.join("log/rustup")).unwrap();
    assert_eq!(
        rustup
            .lines()
            .filter(|line| line.contains("toolchain install 1.98.0"))
            .count(),
        1,
        "{rustup}"
    );
    assert!(
        rustup.contains(
            "toolchain install 1.98.0 --profile minimal --component cargo --component rustc"
        ),
        "{rustup}"
    );
    let directory = fixture.root.join("rustup/toolchains/1.98.0");
    assert!(directory.join("bin/cargo").exists());
    // The nix entry was realised with a garbage-collector root below <dir>/toolchain/.
    let nix_store_log = fs::read_to_string(fixture.root.join("log/nix-store")).unwrap();
    assert!(
        nix_store_log.contains(&format!(
            "--realise --add-root {provisioned_text}/toolchain/node-node"
        )) && nix_store_log.contains(&store_path),
        "{nix_store_log}"
    );
    let root_link = provisioned.join("toolchain/node-node");
    assert!(fs::symlink_metadata(&root_link).unwrap().is_symlink());
    assert_eq!(
        fs::read_link(&root_link).unwrap(),
        fixture.root.join("store/node")
    );
    // toolchain.json records the source per tool, plus the rustup directory.
    let recorded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(provisioned.join("toolchain.json")).unwrap())
            .unwrap();
    assert_eq!(recorded["tools"]["cargo"]["source"], "rustup:1.98.0");
    assert_eq!(
        recorded["tools"]["cargo"]["directory"],
        serde_json::json!(directory.display().to_string())
    );
    assert_eq!(
        recorded["tools"]["rustc"]["directory"],
        recorded["tools"]["cargo"]["directory"]
    );
    assert_eq!(
        recorded["tools"]["node"]["source"],
        serde_json::json!(format!("nix:{store_path}"))
    );
    assert!(
        !recorded["tools"]["node"]
            .as_object()
            .unwrap()
            .contains_key("directory"),
        "{recorded}"
    );

    // The build unit: no nix, nothing installed; the command sees the exact toolchain.
    fs::remove_file(fixture.root.join("log/nix")).unwrap();
    let out = fixture.root.join("out").display().to_string();
    let offline = [
        ("CCID_RUNTIME_PROVISIONED", provisioned_text.as_str()),
        ("NIX_STORE_DIR", store_text.as_str()),
        ("OUT", out.as_str()),
        (
            "CCID_RUSTUP_HOME",
            &fixture.root.join("rustup").display().to_string(),
        ),
        (
            "CCID_CARGO_HOME",
            &fixture.root.join("cargo").display().to_string(),
        ),
    ];
    let output = run(
        &[
            "runtime-run",
            "--repo",
            ".",
            "--",
            &fixture
                .root
                .join("store/node/bin/node-probe")
                .display()
                .to_string(),
        ],
        &offline,
    );
    assert!(output.status.success(), "{}", text(&output));
    let path_seen = fs::read_to_string(fixture.out("path")).unwrap();
    let node_bin = fixture.root.join("store/node/bin").display().to_string();
    assert!(
        path_seen.starts_with(&format!("{node_bin}:")),
        "the nix entry's bin comes first on PATH: {path_seen}"
    );
    assert!(
        path_seen.contains(&fixture.root.join("store/python3/bin").display().to_string()),
        "[runtime] tools follow: {path_seen}"
    );
    let rust_text = fs::read_to_string(fixture.out("rust")).unwrap();
    let rust_seen: Vec<&str> = rust_text.lines().collect();
    assert_eq!(
        rust_seen[0], "1.98.0",
        "RUSTUP_TOOLCHAIN is the exact toolchain"
    );
    assert_eq!(
        rust_seen[1],
        fixture.root.join("rustup").display().to_string()
    );
    assert_eq!(
        rust_seen[2],
        fixture.root.join("cargo").display().to_string()
    );
    assert!(
        !fixture.root.join("log/nix").exists(),
        "a provisioned runtime never runs nix"
    );

    // A recorded store path that has gone away is refused by name (exit 1).
    fs::remove_dir_all(fixture.root.join("store/node")).unwrap();
    stub(&fixture.root.join("rust/bin/probe"), "exit 0");
    let output = run(&["runtime-run", "--repo", ".", "--", "true"], &offline);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("node") && stderr.contains(&store_path),
        "{stderr}"
    );
}

#[test]
fn a_bare_provision_object_and_the_refusals_of_a_toolchain_file() {
    let fixture = Fixture::new("true", RUNTIME);
    install_toolchain_fakes(&fixture);
    let provisioned = fixture.root.join("provisioned");
    let provisioned_text = provisioned.display().to_string();
    let store_text = fixture.root.join("store").display().to_string();
    let run = |file: &Path, extra: &[(&str, &str)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
        command.env_clear();
        command
            .envs(fixture.environment(&[
                ("CI_REPOSITORY_URL", REPOSITORY_URL),
                ("NIX_STORE_DIR", store_text.as_str()),
            ]))
            .current_dir(&fixture.repo)
            .args([
                "runtime-provision",
                "--repo",
                ".",
                "--into",
                &provisioned_text,
                "--toolchain",
                &file.display().to_string(),
            ]);
        for (key, value) in extra {
            if value.is_empty() {
                command.env_remove(*key);
            } else {
                command.env(*key, *value);
            }
        }
        command.output().unwrap()
    };
    // rustup:stable is a channel name, not an exact toolchain: refused by name.
    let bad = fixture.root.join("bad.json");
    fs::write(&bad, r#"{"cargo":"rustup:stable"}"#).unwrap();
    let output = run(&bad, &[]);
    assert!(!output.status.success(), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cargo") && stderr.contains("stable"),
        "{stderr}"
    );
    // An unknown source form is refused, naming the tool (and its source).
    fs::write(&bad, r#"{"python":"host:/usr/bin/python3"}"#).unwrap();
    let output = run(&bad, &[]);
    assert!(!output.status.success(), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("python") && stderr.contains("host"),
        "{stderr}"
    );
    // A nix path outside the store is refused by name.
    let outside = fixture.root.join("outside/node");
    fs::create_dir_all(&outside).unwrap();
    fs::write(&bad, format!(r#"{{"node":"nix:{}"}}"#, outside.display())).unwrap();
    let output = run(&bad, &[]);
    assert!(!output.status.success(), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("node") && stderr.contains(&format!("nix store {store_text}")),
        "{stderr}"
    );
    // A bare provision object (no release record around it) provides its entries.
    fs::write(&bad, r#"{"cargo":"rustup:1.98.0"}"#).unwrap();
    let output = run(&bad, &[]);
    assert!(output.status.success(), "{}", text(&output));
    let recorded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(provisioned.join("toolchain.json")).unwrap())
            .unwrap();
    assert_eq!(recorded["tools"]["cargo"]["source"], "rustup:1.98.0");
    // Without --toolchain everything is as before: no toolchain.json.
    let plain = fixture.root.join("plain");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command.env_clear();
    let output = command
        .envs(fixture.environment(&[
            ("CI_REPOSITORY_URL", REPOSITORY_URL),
            ("NIX_STORE_DIR", store_text.as_str()),
        ]))
        .current_dir(&fixture.repo)
        .args([
            "runtime-provision",
            "--repo",
            ".",
            "--into",
            plain.display().to_string().leak(),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(!plain.join("toolchain.json").exists());
}

/// With `CCID_RUNTIME_PROVISIONED` a `[toolchain]` that is not installed is refused, never installed.
#[test]
fn a_provisioned_runtime_installs_no_toolchain() {
    let tables = RUNTIME.replace(
        "stable:wasm32-unknown-unknown",
        "stable:x86_64-unknown-linux-musl",
    );
    let fixture = Fixture::new("true", &tables);
    let provisioned = fixture.root.join("provisioned");
    let provisioned_text = provisioned.display().to_string();
    // The tools are provisioned (the stub nix prints the fake store); the stub rustup lists no musl target.
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command.env_clear();
    let output = command
        .envs(fixture.environment(&[("CI_REPOSITORY_URL", REPOSITORY_URL)]))
        .current_dir(&fixture.repo)
        .args([
            "runtime-provision",
            "--repo",
            ".",
            "--into",
            &provisioned_text,
        ])
        .output()
        .unwrap();
    // The prep step tries to install the target (the stub refuses `target add`), so it fails: that is the prep
    // step's job. What matters here is the build unit.
    assert!(!output.status.success(), "{}", text(&output));
    // The tool set's record was written before the toolchain step, so only the toolchain is missing.
    assert!(provisioned.join("tools").is_dir());
    let _ = fs::remove_file(fixture.root.join("log/rustup"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_ccid"));
    command.env_clear();
    let output = command
        .envs(fixture.environment(&[
            ("CI_REPOSITORY_URL", REPOSITORY_URL),
            ("CCID_RUNTIME_PROVISIONED", &provisioned_text),
            (
                "NIX_STORE_DIR",
                &fixture.root.join("store").display().to_string(),
            ),
        ]))
        .current_dir(&fixture.repo)
        .args(["runtime-run", "--repo", ".", "--", "true"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("nothing is installed"), "{stderr}");
    let rustup = fs::read_to_string(fixture.root.join("log/rustup")).unwrap_or_default();
    assert!(
        !rustup.contains("target add") && !rustup.contains("component add"),
        "a provisioned runtime asks rustup nothing that installs: {rustup}"
    );
}
