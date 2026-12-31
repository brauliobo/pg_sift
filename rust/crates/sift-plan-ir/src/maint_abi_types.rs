//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[derive(Copy, Clone, Debug, Default)]
pub struct DirSnapInfo {
    pub nsegs: c_int,
    pub nsealed: c_int,
    pub room: c_int,
    pub flags: u32,
    pub in_bo: bool,
    pub in_p0: bool,
    pub retry_at: i64,
}
