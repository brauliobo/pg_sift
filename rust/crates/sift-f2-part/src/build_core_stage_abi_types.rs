//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_STAGE_DIRECT_BUCKETS: usize = 64;

pub const SIFT_STAGE_FANIN_CAP: usize = 64;

pub const SIFT_STAGE_CURSOR_READAHEAD: usize = 262_144;

pub const STAGE_EPOCH_FANIN: c_int = 8;

pub const STAT_BUF_FILE_SEEKS: c_int = 1;

pub const STAT_CHUNKS_DECODED: c_int = 2;

pub const STAT_EVICTIONS: c_int = 3;

pub const STAT_REDUCE_PASSES: c_int = 4;

pub const STAT_VAL_PAYLOAD_DECODED: c_int = 5;

pub const STAT_VAL_TEMP_BYTES: c_int = 6;

pub const STAT_WRITE_PAYLOAD_ROWS: c_int = 7;

/// C-ABI mirror of `StagePosition` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStagePosition {
    pub offset: i64,
    pub fileno: c_int,
    pub _pad: u32,
}

/// C-ABI mirror of `StageHead` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStageHead {
    pub ram: u64,
    pub disk: CStagePosition,
    pub weight: u64,
    pub resident: usize,
    pub spilled: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftF2StageWorkerSlot` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStageWorkerSlot {
    pub heads_dp: u64,
    pub spilled: bool,
    pub _pad0: [u8; 7],
    pub p1_dp: u64,
    pub p1_len: usize,
}

/// C-ABI mirror of `SiftLoserNode` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CLoserNode {
    pub cursor_idx: i32,
    pub _pad: u32,
    pub epoch: i64,
    pub key_hi: u64,
    pub key_lo: u64,
}

const _: () = assert!(core::mem::size_of::<CStagePosition>() == 16);

const _: () = assert!(core::mem::size_of::<CStageHead>() == 48);

const _: () = assert!(core::mem::size_of::<CStageWorkerSlot>() == 32);

const _: () = assert!(core::mem::size_of::<CLoserNode>() == 32);
