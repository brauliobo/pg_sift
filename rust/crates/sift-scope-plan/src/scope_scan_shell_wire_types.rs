//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SJPAR_SHARED_READY: u32 = 0;

pub const SJPAR_LOCAL_FALLBACK: u32 = 1;

pub const SJPAR_ABORTED: u32 = 2;

pub const SIFT_STAT_WORKERS: c_int = 1;

pub const F_DATE_EQ: u32 = 1086;

pub const F_TIMESTAMPTZ_EQ: u32 = 1152;

pub const F_TIMESTAMP_EQ: u32 = 2052;

pub const F_UUID_EQ: u32 = 2956;

/// Mirror of `StarCell` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarCell {
    pub cls: u32,
    pub typid: u32,
    pub native: bool,
    pub _pad0: u8,
    pub typlen: i16,
}
