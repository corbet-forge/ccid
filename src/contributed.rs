//! The guard for contributed projects lives in `ccidx`; this crate gives its overlay checks the manifest and the check
//! runner, which stay here.
pub use ccidx::contributed::*;

use crate::{Environment, Result};
use std::path::Path;

const OVERLAY: Overlay = Overlay {
    select: overlay_select,
    run: overlay_run,
};

fn overlay_select(overlay: &Path, selectors: &[String]) -> Result<Vec<(String, String)>> {
    let (declared, _) = crate::load_manifest(Path::new("/"), overlay)?;
    Ok(crate::select_checks(&declared, selectors)?
        .into_iter()
        .map(|name| {
            let kind = declared.checks[&name].kind.clone();
            (name, kind)
        })
        .collect())
}

fn overlay_run(
    root: &Path,
    overlay: &Path,
    selectors: &[String],
    plan: bool,
    environment: Environment,
) -> Result<()> {
    crate::run_overlay_checks(root, overlay, selectors, plan, environment)
}

pub fn run(action: &Action) -> Result<u8> {
    ccidx::contributed::run(action, &OVERLAY)
}

pub fn check(repo: &Path, manifest: &Path, selectors: &[String], plan: bool) -> Result<()> {
    ccidx::contributed::check(repo, manifest, selectors, plan, &OVERLAY)
}
