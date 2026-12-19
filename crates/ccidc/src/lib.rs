#![forbid(unsafe_code)]
//! ccid letter c: policy checks (advisory exposure, content pins, coverage, first-party, declared fixtures,
//! portable paths).

use ccidl::fleet;
use ccidl::runner;
use ccidl::{failure, set, validate_command, Check, Environment, Result, INTERRUPTED};

pub mod advisories;
pub mod content_pins;
pub mod coverage;
pub mod first_party;
pub mod fixtures;
pub mod portable_paths;
pub mod wasm_runner;
