//! ccid tor: the Tor milestone orchestration (`ccid tor ...`).
#![forbid(unsafe_code)]

pub(crate) use ccidl::{event, failure, Environment, Result, Runner, SOURCE_REVISION};
pub(crate) use ccidv::source::{sha256_file, verify_source};

pub mod tor;
pub mod tor_inputs;
