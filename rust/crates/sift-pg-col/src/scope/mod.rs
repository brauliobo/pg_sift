//! Columnar scope declaration, host hooks, journal, construction, staleness, and trampolines.

pub mod decl;
pub mod declaration;
mod ffi;
pub mod host_a2;
pub mod host_a3;
pub mod host_b2;
pub mod journal;
pub mod journal_guard;
pub mod journal_helpers;
pub mod make;
pub mod stale;
pub mod tramps;
