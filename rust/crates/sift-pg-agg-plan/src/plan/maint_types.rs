use core::ffi::c_int;
use core::mem::size_of;
use sift_pg_core::sys::runtime::maint::sched::CMaintSlot;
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
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintObsView {
    pub rel_obs: *mut CMaintRelObs,
    pub rel_obs_next: *mut u32,
    pub rel_head: *const i32,
    pub slot: *const CMaintSlot,
    pub history: *mut CMaintHistoryEntry,
    pub history_seq: *mut u64,
    pub history_next: *mut u32,
    pub rss_checks: *mut u64,
    pub rss_trim_count: *mut u64,
    pub rss_released_bytes: *mut u64,
    pub rss_peak_rss_bytes: *mut u64,
    pub rss_last_rss_before: *mut u64,
    pub rss_last_rss_after: *mut u64,
    pub rss_last_budget_bytes: *mut u64,
}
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
