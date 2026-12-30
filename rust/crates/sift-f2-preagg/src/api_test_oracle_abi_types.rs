//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CCheckTally {
    pub parts: c_int,
    pub with_preagg: c_int,
    pub cubes: c_int,
    pub granules: c_int,
    pub skipped: c_int,
    pub _pad0: u32,
    pub cells: i64,
    pub mismatched: c_int,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPreaggTally {
    pub granules: c_int,
    pub with_dead: c_int,
    pub corrected: c_int,
    pub rescanned: c_int,
    pub mismatched: c_int,
    pub _pad0: u32,
    pub dead: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPreaggIndexArg {
    pub tally: CPreaggTally,
    pub nparts: c_int,
    pub dim: c_int,
}

#[derive(Copy, Clone, Default, Debug)]
#[repr(C)]
pub struct CExclTally {
    pub granules: c_int,
    pub with_excl: c_int,
    pub corrected: c_int,
    pub rescanned: c_int,
    pub mismatched: c_int,
    pub naive_mismatched: c_int,
    pub dead: i64,
    pub not_null: i64,
    pub overlap: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPreaggExclArg {
    pub tally: CExclTally,
    pub dim: c_int,
    pub nullcol: c_int,
}
