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

/// `std::process::Command` that starts with `CCID_PLACEMENT_FILE` set to [`PLACEMENT_FIXTURE`] (on the child
/// only, never in this process, so parallel tests cannot race). A test that needs another placement, or none,
/// still says so with `.env(..)` or `.env_remove(..)` after `new`.
pub(crate) struct Command(std::process::Command);

impl Command {
    pub(crate) fn new(program: impl AsRef<std::ffi::OsStr>) -> Self {
        let mut command = std::process::Command::new(program);
        command.env("CCID_PLACEMENT_FILE", PLACEMENT_FIXTURE);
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
