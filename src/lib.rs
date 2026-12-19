//! The library of the `ccid` package: everything lives in the workspace crates (`crates/`); `ccidmain` holds what has
//! not reached its letter yet and re-exports the rest, so `ccid::<module>` paths keep working.
#![forbid(unsafe_code)]

pub use ccidh::push;
pub use ccidmain::*;
