//! ccid b: caches, toolchains, the check shell and the runtime.
#![forbid(unsafe_code)]

use ccidl::{event, failure, set, value, Environment, Result, Runner, INTERRUPTED};
use ccidv::source::sha256_file;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub mod cache;
pub mod check_shell;
pub mod compile_cache;
pub mod runtime;
pub mod rustc_diag;
#[cfg(unix)]
pub mod toolchain;
pub mod typescript_cache;
