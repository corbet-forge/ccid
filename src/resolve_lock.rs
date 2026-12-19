//! The npm lock resolution lives in `ccidt`; the manifest it reads stays here.
pub use ccidt::resolve_lock::*;

use crate::Result;
use std::path::Path;

pub fn run(repo: &Path, manifest: &Path, npm: bool) -> Result<u8> {
    ccidt::resolve_lock::run(repo, manifest, npm, |repo, manifest| {
        Ok(crate::load_manifest(repo, manifest)?.0.resolve)
    })
}
