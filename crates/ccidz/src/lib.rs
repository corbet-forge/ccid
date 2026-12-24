//! ccid z: admission, budget, the heavy lock and the memory gate.
#![forbid(unsafe_code)]

// `admission` starts with `use super::*;`: these are the names it reached in the root crate.
use ccidl::{event, failure, set, value, Environment, Result, INTERRUPTED};
use serde_json::json;
use std::{
    fs, io,
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub mod admission;
pub mod budget;
pub mod heavy_lock;
pub mod memory_gate;

use budget::positive;
pub use budget::{budget, Budget};
