//! Pure-Rust data records and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const JOURNAL_MEMO_N: usize = 4;

pub const GROUPS_MEMO_N: usize = 4;

pub const GROUPS_MEMO_KEYS: usize = 64;

pub const GROUPS_MEMO_GROUPS: usize = 4096;

/// C-ABI mirror of `SiftConnStamp` (`src/col/api/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftConnStampC {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

#[derive(Debug, Clone, Default)]
pub struct GroupsMemoEntry {
    pub used: u64,
    pub index: u32,
    pub scope: c_int,
    pub gen_val: u64,
    pub lineage: u64,
    pub xmin: u32,
    pub keys: Vec<i64>,
    pub groups: Vec<i64>,
}
