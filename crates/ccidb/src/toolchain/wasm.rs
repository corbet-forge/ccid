//! What every run of the wasm tests needs, for `ccid toolchain wasm-test` and for the wasm
//! execution of the coverage.

use super::{runner_reports, wasm_bindgen, wasm_bindgen_directory, wasm_bindgen_version};
use crate::{Environment, Result};
use std::{
    ffi::{OsStr, OsString},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// A variable that has a value.
pub fn set_in<'a>(environment: &'a Environment, name: &str) -> Option<&'a OsStr> {
    environment
        .get(OsStr::new(name))
        .map(OsString::as_os_str)
        .filter(|value| !value.is_empty())
}

/// The executable file `program` of the environment's `PATH`.
pub fn on_path(program: &str, environment: &Environment) -> Option<PathBuf> {
    std::env::split_paths(set_in(environment, "PATH")?)
        .map(|directory| directory.join(program))
        .find(|file| {
            std::fs::metadata(file)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// The values of every wasm run, unless the caller has set them.
pub fn defaults(environment: &mut Environment) {
    for (name, value) in [
        ("CC_wasm32_unknown_unknown", "clang"),
        ("CARGO_INCREMENTAL", "0"),
    ] {
        if set_in(environment, name).is_none() {
            environment.insert(name.into(), value.into());
        }
    }
    if set_in(environment, "CHROME_BIN").is_none() {
        if let Some(chrome) = on_path("chromium", environment) {
            environment.insert("CHROME_BIN".into(), chrome.into_os_string());
        }
    }
}

/// The directory to put first on `PATH` for the test runner of `Cargo.lock`. `None` when there is
/// nothing to add: the caller has a runner of its own, so nothing is fetched and the lock is not
/// asked, or the `wasm-bindgen-test-runner` on `PATH` has the lock's version. Only else is it fetched.
pub fn test_runner_directory(
    repo: &Path,
    own_runner: bool,
    environment: &Environment,
) -> Result<Option<PathBuf>> {
    if own_runner {
        return Ok(None);
    }
    if let Some(found) = on_path("wasm-bindgen-test-runner", environment) {
        let version = wasm_bindgen_version(repo)?;
        if found
            .parent()
            .is_some_and(|directory| runner_reports(directory, &version))
        {
            return Ok(None);
        }
    }
    wasm_bindgen(repo, &wasm_bindgen_directory(environment), environment).map(Some)
}
