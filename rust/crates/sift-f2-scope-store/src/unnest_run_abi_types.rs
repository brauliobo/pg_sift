//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub use sift_abi::ffi::CSiftF2PullStats as CUnPullStats;

/// C-ABI mirror of `UnMap` (`src/col/f2/agg/unnest/int.h`, 12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnMap {
    pub group: c_int,
    pub key: c_int,
    pub value: c_int,
}
