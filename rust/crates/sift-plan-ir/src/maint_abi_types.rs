//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::mem::size_of;

/// C-ABI mirror of `SiftMaintRelObs` (`src/core/maint/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRelObs {
    pub db: u32,
    pub rel: u32,
    pub runs: u64,
    pub total_bytes_written: u64,
    pub last_bytes_written: u64,
    pub total_ms: u64,
    pub reused_batches: u64,
    pub rebuilt_batches: u64,
    pub preagg_scans: u64,
    pub delta_rows_overlaid: u64,
    pub base_fallbacks: u64,
    pub synced_base_ver: u64,
    pub synced_index_relnum: u32,
    pub synced_base_relnum: u32,
    pub last_trigger: u8,
    pub pad: [u8; 31],
}

const _: () = assert!(size_of::<CMaintRelObs>() == 128);

/// C-ABI mirror of `SiftMaintHistoryEntry` (`src/core/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintHistoryEntry {
    pub seq: u64,
    pub db: u32,
    pub rel: u32,
    pub started_at: i64,
    pub finished_at: i64,
    pub duration_ms: i64,
    pub scanned_rows: i64,
    pub copied_rows: i64,
    pub carried_rows: i64,
    pub bytes_written: i64,
    pub wal_bytes: i64,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub blocks_shrunk: i64,
    pub sqlstate: u32,
    pub rebuild_reasons: u16,
    pub shrink_blocked: u16,
    pub kind: u8,
    pub tier: u8,
    pub step: u8,
    pub trigger: u8,
    pub am: u8,
    pub flags: u8,
    pub pad: [u8; 10],
}

const _: () = assert!(size_of::<CMaintHistoryEntry>() == 128);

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
