//! ccid f: the resolver pre-step (`cfrg resolve`).
#![forbid(unsafe_code)]

use ccidl::{failure, read_named, Environment, Result, Runner, INTERRUPTED};

pub mod resolver;
