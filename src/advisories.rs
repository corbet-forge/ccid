//! The advisory exposure policy lives in `ccidc`; the manifest it reads stays here.
pub use ccidc::advisories::*;

use crate::Result;
use std::path::Path;

pub fn run(repo: &Path, manifest: &Path) -> Result<u8> {
    ccidc::advisories::run(repo, manifest, |repo, manifest| {
        Ok(crate::load_manifest(repo, manifest)?.0.advisories)
    })
}
