//! Canonical shared C-ABI constants and `#[repr(C)]` layout mirrors for `sift-ffi`.
//!
//! Single source of truth for PostgreSQL and Sift C-ABI definitions shared across
//! FFI modules (verified against C headers by `scripts/check/rust-abi.py --sigs`).

#[allow(dead_code)]
pub(crate) mod consts;
#[allow(dead_code)]
pub(crate) mod consts_shared;
#[allow(dead_code)]
pub(crate) mod externs;
#[allow(dead_code)]
pub(crate) mod pg_types;
#[allow(dead_code)]
pub(crate) mod sift_types;

#[allow(unused_imports)]
pub(crate) use consts::*;
#[allow(unused_imports)]
pub(crate) use pg_types::*;
#[allow(unused_imports)]
pub(crate) use sift_types::*;
