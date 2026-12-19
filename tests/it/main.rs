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
mod channel;
mod cli;
mod content_pins;
#[cfg(unix)]
mod contributed;
#[cfg(unix)]
mod coverage_run;
mod declared_fixtures;
mod dependency_resolution;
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
mod prose_cli;
mod quality_cli;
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
const MACHINE_ADMISSION: [&str; 8] = [
    "CI_MAX_MEMORY_PSI_AVG10",
    "CI_MAX_IO_PSI_AVG10",
    "CI_ADMISSION_WAIT_SECONDS",
    "CI_MIN_AVAILABLE_MB",
    "CI_ADMISSION_DIR",
    "CCID_ADMISSION_HELD",
    "HEAVY_LOCK",
    "HEAVY_LOCK_HELD",
];

/// The heavy-eval lock of this test process: never the machine's (2026-12-19 a test run hung an hour
/// behind other sessions' queued Nix jobs). `CCID_HEAVY_LOCK`, the name a runner slot uses
/// (ccidz heavy_lock.rs: the `CCID_` prefix keeps the checks' cache keys free of the path).
fn private_heavy_lock() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ccid-it-{}.heavy-eval.lock", std::process::id()))
}

/// `std::process::Command` that starts with `CCID_PLACEMENT_FILE` set to [`PLACEMENT_FIXTURE`] (on the child
/// only, never in this process, so parallel tests cannot race). A test that needs another placement, or none,
/// still says so with `.env(..)` or `.env_remove(..)` after `new`.
/// It also removes the machine's admission gates and gives the child a private heavy-eval lock.
pub(crate) struct Command(std::process::Command);

impl Command {
    pub(crate) fn new(program: impl AsRef<std::ffi::OsStr>) -> Self {
        let mut command = std::process::Command::new(program);
        command.env("CCID_PLACEMENT_FILE", PLACEMENT_FIXTURE);
        for name in MACHINE_ADMISSION {
            command.env_remove(name);
        }
        command.env("CCID_HEAVY_LOCK", private_heavy_lock());
        Self(command)
    }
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
fn test_processes_never_inherit_the_machine_admission_or_heavy_lock() {
    let command = Command::new("true");
    let envs: std::collections::HashMap<_, _> = command.get_envs().collect();
    for name in MACHINE_ADMISSION {
        assert_eq!(envs.get(std::ffi::OsStr::new(name)), Some(&None), "{name}");
    }
    assert_eq!(
        envs.get(std::ffi::OsStr::new("CCID_HEAVY_LOCK")),
        Some(&Some(private_heavy_lock().as_os_str()))
    );
}
