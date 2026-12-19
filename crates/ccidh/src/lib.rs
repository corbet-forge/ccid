//! ccid h: shared newest-head push coalescing (`push`). The `pub(crate) use` lines keep the moved module's
//! `crate::` paths valid.
#![forbid(unsafe_code)]

pub(crate) use ccidb::cache;
pub(crate) use ccidl::{event, failure, Environment, Result, Runner, INTERRUPTED, SOURCE_REVISION};
pub(crate) use ccidmain::jobs;
pub(crate) use ccidx::contributed;
pub(crate) use ccidz::{admission, budget};

pub mod push;
