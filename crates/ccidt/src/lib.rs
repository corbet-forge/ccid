//! ccid t: floating dependencies and lock refresh.
#![forbid(unsafe_code)]

pub(crate) use ccidb::{cache, compile_cache};
pub(crate) use ccidl::{
    event, failure, fleet, set, value, Check, Environment, Result, Runner, INTERRUPTED,
};
pub(crate) use ccidv::source::verify_source;
pub(crate) use ccidx::contributed;
pub(crate) use ccidz::{admission, budget};

pub mod dependency;
pub mod float;
pub mod lock_refresh;
pub mod resolve_lock;
