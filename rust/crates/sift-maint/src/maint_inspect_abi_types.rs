//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan-cold` (`#![forbid(unsafe_code)]`).

pub const SIFT_MAINT_REL_OBS: usize = 512;

pub const SIFT_MAINT_HISTORY_SLOTS: usize = 256;

/// C-ABI mirror of `SiftRssReleaseReport` (`src/core/memtrack.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRssReleaseReport {
    pub rss_before_bytes: u64,
    pub rss_after_bytes: u64,
    pub released_bytes: u64,
    pub budget_bytes: u64,
    pub trimmed: bool,
    pub _pad: [u8; 7],
}

#[derive(Debug)]
pub struct SiftMaintHistoryNoteStepArgs {
    pub db: u32,
    pub rel: u32,
    pub kind: u32,
    pub tier: u32,
    pub step: u32,
    pub trigger: u32,
    pub flags: u8,
    pub started_at: i64,
    pub bytes_written: i64,
    pub wal_bytes: i64,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub shrink_blocked: u16,
    pub sqlstate: u32,
}
