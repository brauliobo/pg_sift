//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftCompactCut` in `src/col/f2/f2.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCompactCut {
    pub slot: c_int,
    pub at: i64,
    pub tier: bool,
    pub epoch_kind: u32,
    pub epoch_mult: u32,
    pub time_unit: i64,
}

const _: () = assert!(core::mem::size_of::<SiftCompactCut>() == 40);

/// C-ABI mirror of `SiftCompactL0Pressure` in `src/col/f2/f2.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftCompactL0Pressure {
    pub total_l0: u64,
    pub npartitions: u32,
    pub max_part_l0: u32,
    pub partitions_with_pair: u32,
    pub target_part_id: u64,
    pub aggregate_crowded: bool,
    pub partition_pressured: bool,
}

const _: () = assert!(core::mem::size_of::<SiftCompactL0Pressure>() == 40);
