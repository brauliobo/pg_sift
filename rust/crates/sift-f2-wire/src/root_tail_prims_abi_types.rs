//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_TAIL_MOVE_HOLDERS: usize = 32;

pub const TAIL_PART: u32 = 0;

pub const TAIL_SCOPE: u32 = 1;

pub const TAIL_SCOPE_CHUNK: u32 = 2;

pub const PIECES_MOVED: c_int = 0;

pub const PIECES_NO_ROOM: c_int = 1;

pub const PIECES_SKIPPED: c_int = 2;

pub const SIFT_FSM_REHOME_SLACK: u32 = 4;

/// C-ABI mirror of `ScopeChunkExtent` (`src/col/skip/skip.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeChunkExtent {
    pub chunk_gen: u64,
    pub len: u64,
    pub header_blk: u32,
    pub extent_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTailIoSnap {
    pub hits: i64,
    pub reads: i64,
    pub dirtied: i64,
    pub written: i64,
    pub wal: u64,
    pub temp_read: i64,
    pub temp_written: i64,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct CTailOwnerCounters {
    pub list_pages: u64,
    pub page_writes: u64,
    pub owner_writes: u64,
    pub owner_peak: u64,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct CTailLockRes {
    pub lock_skipped: bool,
    pub standby_skipped: bool,
}
