//! One integration-test binary for ccid.
//!
//! Every former `tests/*.rs` file is a module here (build-efficiency rule 1),
//! so the crate and its dependency closure are linked once per test run instead
//! of once per file. Test function names and inner modules are unchanged; a
//! test path gains the former file name as its first segment (for example
//! `cache_acceptance::...`), which is what `tests/it/cache_acceptance.rs` and
//! `tests/it/native_compile_cache.rs` select in `.ci/ccid.toml`.
//!
//! A test file stays separate only for process-global state, `harness = false`
//! or a tier that must run in its own process. None of ccid's files needs any
//! of that: they share no global state, and the two `#[ignore]`d acceptance
//! tests only spawn their own subprocesses.

#![forbid(unsafe_code)]

mod advisories;
mod cache_acceptance;
mod cargo_target;
#[cfg(unix)]
mod ccmp_shim;
mod channel;
mod cli;
mod content_pins;
#[cfg(unix)]
mod contributed;
#[cfg(unix)]
mod coverage_run;
mod declared_fixtures;
mod dependency_resolution;
mod duplicate_runs;
#[cfg(unix)]
mod fake_forge;
mod first_party;
mod fleet;
mod float;
mod freshness;
mod job_execution;
#[cfg(unix)]
mod job_runtime;
#[cfg(unix)]
mod measure_inputs;
mod native_compile_cache;
mod pipeline;
#[cfg(target_os = "linux")]
mod proof_watch;
mod prose_cli;
mod quality_cli;
mod quick;
#[cfg(unix)]
mod release;
#[cfg(unix)]
mod release_render;
mod render;
mod render_golden;
mod resolve_lock;
mod resolver_config;
mod retired_mirror;
mod security;
mod skips;
#[cfg(unix)]
mod surface;
#[cfg(unix)]
mod toolchain;
#[cfg(unix)]
mod upstream_sync;

/// The placement copy every test of this binary uses: the committed fixture, whatever the machine's own
/// `CCID_PLACEMENT_FILE` names (or does not name, or names a file this sandbox cannot see).
const PLACEMENT_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/crates/ccidx/src/contributed/fixtures/placement.json"
);

/// The machine's admission gates as a CI runner exports them. A test's processes never inherit them:
/// a ccid child would otherwise wait for the host's memory or I/O pressure inside a test whose own
/// `CI_TIMEOUT` is seconds (2026-12-19: seven deadline failures at load 190 to 200, each child held
/// 30 s by the memory-pressure gate). A test that exercises a gate sets it itself, after `new`.
const MACHINE_ADMISSION: [&str; 13] = [
    "CI_MAX_MEMORY_PSI_AVG10",
    "CI_MAX_MEMORY_PSI_AVG60",
    "CI_MEMORY_GATE",
    "CI_MEMORY_CLASS",
    "CI_MEMORY_PEAK_MIB",
    "CI_MAX_IO_PSI_AVG10",
    "CI_ADMISSION_WAIT_SECONDS",
    "CI_MIN_AVAILABLE_MB",
    "CI_ADMISSION_DIR",
    "CCID_ADMISSION_HELD",
    "HEAVY_LOCK",
    "HEAVY_LOCK_HELD",
    "CIDA_ADMIT_PRESSURE_AVG60_GATE",
];

/// The heavy-eval lock of this test process: never the machine's (2026-12-19 a test run hung an hour
/// behind other sessions' queued Nix jobs). `CCID_HEAVY_LOCK`, the name a runner slot uses
/// (ccidz heavy_lock.rs: the `CCID_` prefix keeps the checks' cache keys free of the path).
fn private_heavy_lock() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ccid-it-{}.heavy-eval.lock", std::process::id()))
}

/// The memory gate's seat and state directory of this test process: never the machine's, so a child never
/// queues behind other sessions' jobs (2026-12-19 a test run hung an hour that way). Made here: cida
/// never creates a seat directory it is given.
fn private_gate() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ccid-it-{}.gate", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the test's gate directory");
    dir
}

/// What a job hands the checks it runs, which no child of a test may inherit: the job's real target directory and its
/// held lock (a child `ccid check` would build in, and write to, the job's own cache), and the moon task's cache-child
/// state (2026-12-19: a test's `ccid check` ran in the runner's shared target; later runs there failed).
const JOB_ROUTING: [&str; 6] = [
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET_DIR",
    "CCID_TARGET_LOCK_HELD",
    "CCID_CACHE_CHILD",
    "CCID_RECEIPT",
    "CCID_TOOL_IDENTITY",
];

/// `std::process::Command` that starts with `CCID_PLACEMENT_FILE` set to [`PLACEMENT_FIXTURE`] (on the child
/// only, never in this process, so parallel tests cannot race). A test that needs another placement, or none,
/// still says so with `.env(..)` or `.env_remove(..)` after `new`.
/// It also removes the machine's admission gates and the job's routing ([`JOB_ROUTING`]) and gives the child a private
/// heavy-eval lock and memory gate; a test that needs its own target still sets `CARGO_TARGET_DIR` after `new`.
pub(crate) struct Command(std::process::Command);

impl Command {
    pub(crate) fn new(program: impl AsRef<std::ffi::OsStr>) -> Self {
        let mut command = std::process::Command::new(program);
        isolate(&mut command);
        Self(command)
    }
}

/// What [`Command::new`] gives every child: the placement fixture, no machine admission gates, a private heavy-eval
/// lock and memory gate, a private cache root, and none of the job's routing or `CCID_` variables.
fn isolate(command: &mut std::process::Command) {
    for name in MACHINE_ADMISSION.iter().chain(&JOB_ROUTING) {
        command.env_remove(name);
    }
    // Every `CCID_` name the job exported (result and remote caches, scratch root, channel and fleet files, tokens): a test
    // that needs one sets it after `new`.
    let named: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .chain(command.get_envs().map(|(name, _)| name.to_owned()))
        .filter(|name| name.to_string_lossy().starts_with("CCID_"))
        .collect();
    for name in named {
        command.env_remove(name);
    }
    // Every `CIDA_ADMIT_` name the host exported: the `cida` gate reads them
    // from the environment a test child receives, so none may leak in.
    let named: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .chain(command.get_envs().map(|(name, _)| name.to_owned()))
        .filter(|name| name.to_string_lossy().starts_with("CIDA_ADMIT_"))
        .collect();
    for name in named {
        command.env_remove(name);
    }
    command.env("CCID_PLACEMENT_FILE", PLACEMENT_FIXTURE);
    command.env("CCID_HEAVY_LOCK", private_heavy_lock());
    command.env("CIDA_ADMIT_SHARED_DIR", private_gate());
    command.env("CIDA_ADMIT_STATE", private_gate());
    // A child that names no target derives a pool under the cache root: this process's own, never the machine's.
    command.env("CI_CACHE_ROOT", private_cache_root());
}

/// The cache root children of this test process derive their target directories under (see [`isolate`]).
fn private_cache_root() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ccid-it-{}.cache", std::process::id()))
}

impl std::ops::Deref for Command {
    type Target = std::process::Command;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Command {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Write a program a test, or a process it starts, will run. The file is written by a child
/// process, so this test process never holds a writable descriptor of it: a fork on another test
/// thread cannot carry one into its own child, and running the file never meets "Text file busy"
/// (ETXTBSY), which writing and running in the same process does under load.
#[cfg(unix)]
pub(crate) fn write_program(path: &std::path::Path, content: impl AsRef<[u8]>) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut writer = std::process::Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(content.as_ref())
        .unwrap();
    assert!(
        writer.wait().unwrap().success(),
        "cannot write {}",
        path.display()
    );
}

/// `text` with its `ccid-render-stamp` line (the line after the marker)
/// removed: the stamp-blind comparison goldens use, because the stamp names
/// the build that ran, not the body. Presence on a fresh render is asserted
/// by `a_fresh_render_carries_the_stamp` in `crates/ccidmain/src/render.rs`.
pub(crate) fn without_stamp(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > 1 && lines[1].starts_with("# ccid-render-stamp:") {
        lines.remove(1);
    }
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// `ccid::render::render` in this process, against only the placement fixture (the environment is passed, not set).
pub(crate) fn render_with_fixture(
    repo: &std::path::Path,
    manifest: &std::path::Path,
    check: bool,
) -> ccid::Result<ccid::render::Report> {
    let mut environment = ccid::Environment::default();
    environment.insert("CCID_PLACEMENT_FILE".into(), PLACEMENT_FIXTURE.into());
    ccid::render::render_in(repo, manifest, check, &environment)
}

#[test]
fn test_processes_never_inherit_the_machine_admission_or_memory_gate() {
    let command = Command::new("true");
    let envs: std::collections::HashMap<_, _> = command.get_envs().collect();
    for name in MACHINE_ADMISSION {
        assert_eq!(envs.get(std::ffi::OsStr::new(name)), Some(&None), "{name}");
    }
    assert_eq!(
        envs.get(std::ffi::OsStr::new("CCID_HEAVY_LOCK")),
        Some(&Some(private_heavy_lock().as_os_str()))
    );
    let gate = private_gate();
    for name in ["CIDA_ADMIT_SHARED_DIR", "CIDA_ADMIT_STATE"] {
        assert_eq!(
            envs.get(std::ffi::OsStr::new(name)),
            Some(&Some(gate.as_os_str())),
            "{name}"
        );
    }
}

/// No child of a test sees the job's target, cache-child state or any other `CCID_` variable, whatever the job exported,
/// and a child that derives its target does so under this process's own cache root.
#[cfg(unix)]
#[test]
fn a_test_child_never_builds_in_the_jobs_target() {
    // The job's values, as a runner's `test` check hands them to cargo test (set on this child only: no race).
    let mut command = std::process::Command::new("sh");
    for (name, value) in [
        ("CARGO_TARGET_DIR", "/job/target"),
        ("CARGO_BUILD_TARGET_DIR", "/job/target"),
        ("CCID_TARGET_LOCK_HELD", "/job/target"),
        ("CCID_CACHE_CHILD", "1"),
        ("CCID_RECEIPT", ".ccid/results/test.jsonl"),
        ("CCID_TOOL_IDENTITY", "x"),
        ("CCID_RESULT_CACHE", "/job/verdicts"),
        ("CI_CACHE_ROOT", "/job/cache"),
    ] {
        command.env(name, value);
    }
    isolate(&mut command);
    let output = command
        .args([
            "-c",
            "printf '%s|%s|%s|%s|%s|%s|%s|%s' \"${CARGO_TARGET_DIR-unset}\" \"${CARGO_BUILD_TARGET_DIR-unset}\" \"${CCID_TARGET_LOCK_HELD-unset}\" \"${CCID_CACHE_CHILD-unset}\" \"${CCID_RECEIPT-unset}\" \"${CCID_TOOL_IDENTITY-unset}\" \"${CCID_RESULT_CACHE-unset}\" \"$CI_CACHE_ROOT\"",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "unset|unset|unset|unset|unset|unset|unset|{}",
            private_cache_root().display()
        )
    );
}
