//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const BSORT_PHASE_GROW_RUN_BUFFER: u32 = 0;

pub const BSORT_PHASE_RUN_ROOM: u32 = 1;

pub const BSORT_PHASE_FINISH_RUN: u32 = 2;

pub const BSORT_PHASE_WRITE_RUN_RECORD: u32 = 3;

pub const BSORT_PHASE_SPILL_CURRENT_RUN: u32 = 4;

pub const BSORT_PHASE_ROW_BUFFER: u32 = 5;

pub const BSORT_PHASE_HEAP_INIT_RUNS: u32 = 6;

pub const BSORT_PHASE_MERGE_GROUP: u32 = 7;

pub const BSORT_PHASE_MATERIALIZE_RANDOM: u32 = 8;

pub const BSORT_PHASE_MERGE_RUNS: u32 = 9;

pub const BSORT_PHASE_READ_RANDOM_ROW: u32 = 10;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRandHdr {
    pub prev_fileno: i32,
    pub len: u32,
    pub prev_offset: i64,
}
sift_abi::record!(BsRandHdr { prev_fileno: i32, len: u32, prev_offset: i64 });
