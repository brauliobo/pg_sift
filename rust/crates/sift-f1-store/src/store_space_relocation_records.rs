//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const CUT_LOCK_WAIT_MS: i32 = 250;

pub const CUT_LOCK_NAP_MS: i32 = 1;

pub const SHRINK_BLOCKED_BY_STANDBY: u16 = 1;

pub const SIFT_SHRINK_SNAPSHOT: u16 = 3;

pub const STORE_JOB_MERGE: u32 = 2;

pub const STORE_JOB_REWRITE: u32 = 3;

pub const SIFT_CHAIN_BELOW_FALLBACK: u32 = 1;

pub const SIFT_CHAIN_BELOW_DEFER: u32 = 2;

pub const PC_PART_GEN: usize = 1;

pub const PC_LEVEL: usize = 2;

pub const PC_KIND: usize = 3;

pub const PC_ROWS: usize = 4;

pub const PC_DEAD_ROWS: usize = 5;

pub const PC_BYTES: usize = 6;

pub const PC_GRANULES: usize = 7;

pub const PC_EXTENTS: usize = 8;

pub const PC_HAS_DV: usize = 9;

pub const PC_UNFROZEN: usize = 10;

pub const PC_MIN_XID: usize = 11;

pub const PC_MAX_XID: usize = 12;

pub const PC_PREAGG_BYTES: usize = 13;

pub const PC_NCOLS: usize = 14;

pub const ST_UTIL_PCT: usize = 17;

pub const ST_DATA_BYTES: usize = 18;

pub const ST_META_BYTES: usize = 19;

pub const ST_L0_SLABS: usize = 26;

pub const ST_L0_PARTS: usize = 27;

pub const ST_L1_PARTS: usize = 28;

pub const STATUS_GRANULES_COLUMN: usize = 32;

pub const ST_MAINT_DUE: usize = 36;

pub const STATUS_MAINT_FAILURES_COLUMN: usize = 37;

pub const ST_LAST_MAINT_AT: usize = 38;

#[derive(Debug)]
#[repr(C)]
pub struct ShrinkNote {
    pub why: u16,
    pub _pad: [u8; 6],
    pub shrunk: i64,
}

#[derive(Debug)]
#[repr(C)]
pub struct SpaceChainArg {
    pub keep: u32,
    pub deferred: bool,
}

#[derive(Debug)]
#[repr(C)]
pub struct StoreMaintenanceResult {
    pub busy: bool,
    pub _p0: [u8; 7],
    pub dead_rows: i64,
    pub promoted: i32,
    pub merged: i32,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub step: u32,
    pub shrink_blocked: u16,
    pub _p1: u16,
}
