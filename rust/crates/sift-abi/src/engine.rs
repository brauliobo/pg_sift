//! Engine entries whose accessor traits live in leaf crates: defined here so those crates implement them.

pub const SIFT_GOAL_BACKGROUND: i32 = 1;
pub const GOAL_REWRITE: i32 = 3;
pub const SIFT_GOAL_VACUUM: i32 = 2;
pub const JOB_PROMOTE: i32 = 1;
pub const JOB_MERGE: i32 = 2;
pub const JOB_REWRITE: i32 = 3;
pub const SIFT_STEP_FAILED: i32 = 2;
pub const MAINT_FAILURES_COLUMN: usize = 37;

use core::mem::{offset_of, size_of};

/// C-ABI `SiftSegEntry` matching `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftSegEntry {
    pub generation: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}
const _: () = assert!(size_of::<CSiftSegEntry>() == 56);
const _: () = assert!(offset_of!(CSiftSegEntry, generation) == 0);
const _: () = assert!(offset_of!(CSiftSegEntry, kind) == 8);
const _: () = assert!(offset_of!(CSiftSegEntry, header_blk) == 12);
const _: () = assert!(offset_of!(CSiftSegEntry, ndocs) == 32);
const _: () = assert!(offset_of!(CSiftSegEntry, bytes) == 48);

/// Active superblock summary (`src/core/span.h` `SiftTidBridgeSB`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftTidBridgeSB<const WORDS: usize> {
    pub sb: u32,
    pub first_page_idx: u32,
    pub page_mask: [u64; WORDS],
    pub lossy_mask: [u64; WORDS],
    pub sb_blk_bloom: u64,
    pub active_pages: u32,
    pub pad: u32,
}

/// Per-page container descriptor (`src/core/span.h` `SiftTidBridgePage`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftTidBridgePage {
    pub kind: u8,
    pub n: u8,
    pub page_in_sb: u16,
    pub payload_off: u32,
    pub side_off: u32,
}
const _: () = assert!(size_of::<SiftTidBridgePage>() == 12);
