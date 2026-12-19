//! The cargo dependency resolution lives in `ccidt`; the check engine it validates with stays here.
// Nothing in this crate names the other items any more (only `resolve_cargo`, below); the shim keeps `lib.rs` untouched until S-clean.
#[allow(unused_imports)]
pub use ccidt::dependency::*;

use crate::Result;
use std::path::Path;

pub fn resolve_cargo(
    repo: &Path,
    output_dir: &Path,
    validation_checks: &[String],
    generate_lockfile: bool,
    plan: bool,
) -> Result<()> {
    ccidt::dependency::resolve_cargo(
        repo,
        output_dir,
        validation_checks,
        generate_lockfile,
        plan,
        crate::run_checks_with_environment,
    )
}
