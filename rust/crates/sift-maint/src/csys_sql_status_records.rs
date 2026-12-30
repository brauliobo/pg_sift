//! Pure-Rust data records and constants extracted from `sift-pg-runtime` (`#![forbid(unsafe_code)]`).

pub const ST_RELATION: usize = 0;

pub const ST_TABLE_NAME: usize = 1;

pub const ST_AM: usize = 2;

pub const ST_FORMAT_MAJOR: usize = 3;

pub const ST_FORMAT_MINOR: usize = 4;

pub const ST_FORMAT_NOTE: usize = 5;

pub const ST_STATE: usize = 6;

pub const ST_QUARANTINED: usize = 7;

pub const ST_QUARANTINE_REASON: usize = 8;

pub const ST_LIVE_ROWS: usize = 9;

pub const ST_DEAD_ROWS: usize = 10;

pub const ST_DIRTY_ROWS: usize = 11;

pub const ST_DEAD_PCT: usize = 12;

pub const ST_SIZE_BYTES: usize = 13;

pub const ST_HEAP_BYTES: usize = 14;

pub const ST_B_PER_ROW: usize = 15;

pub const ST_COMPRESSION_RATIO: usize = 16;

pub const ST_FREE_BYTES: usize = 22;

pub const ST_REUSABLE_BYTES: usize = 23;

pub const ST_VBLOCKS_LEFT: usize = 34;

pub const ST_MAINT_RUNNING: usize = 35;

pub const ST_LAST_SHRINK_AT: usize = 39;

pub const ST_SHRINK_BLOCKED_BY: usize = 40;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStatusCandidate {
    pub relid: u32,
    pub heap: u32,
    pub am: u32,
    pub valid: bool,
    pub building: bool,
}
