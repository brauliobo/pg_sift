//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const DUE_NONE: u32 = 0;

pub const DUE_SLAB_FLUSH: u32 = 1;

pub const DUE_PEND_DEL: u32 = 2;

pub const DUE_COL_DELTA_FOLD: u32 = 3;

pub const DUE_L0_COMPACT: u32 = 4;

pub const DUE_DEAD_REWRITE: u32 = 5;

pub const DUE_PEND_DEL_SHORT: u32 = 6;

pub const DUE_SCOPE_REFRESH: u32 = 7;

pub const DUE_SPLIT: u32 = 8;

pub const DUE_MERGE: u32 = 9;

pub const DUE_TAIL_SHRINK: u32 = 10;

pub const SIFT_PARTENTRY_SPLITTING: u32 = 1 << 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Free {
    pub reusable_blocks: u64,
    pub reusable_extents: u64,
    pub quarantine_blocks: u64,
    pub struct_pending_blocks: u64,
    pub quarantine_extents: u64,
    pub meta_free_blocks: u64,
    pub tail_blocks: u64,
    pub largest_extent: u64,
}
