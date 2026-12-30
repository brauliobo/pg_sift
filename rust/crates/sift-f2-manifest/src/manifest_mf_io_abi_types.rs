//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

pub const SIFT_PARTENTRY_PACK_SHIFT: u32 = 6;

pub const SIFT_PARTENTRY_PACK_MASK: u32 = 3 << SIFT_PARTENTRY_PACK_SHIFT;

pub const SIFT_ROCOMPAT_PACK_COUNTS: u64 = 1 << 7;

pub const OWNER_LEAVES: u32 = 32;

pub const OWNER_RUN: i64 = 256;

pub const SIFT_SCOPE_ORD_MAX: u16 = 65534;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanTailStats {
    pub addr_frac: f64,
    pub has_l0: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CSiftPlanTailStats>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftOwnerStats {
    pub probes: u64,
    pub checks: u64,
    pub reads: u64,
    pub writes: u64,
    pub staged: u64,
    pub retired: u64,
    pub conflicts: u64,
    pub publications: u64,
    pub list_pages: u64,
    pub descriptors: u64,
    pub locked_pages: u64,
    pub spill_read: u64,
    pub spill_written: u64,
    pub alloc_pages: u64,
    pub alloc_wal: u64,
    pub queue_pages: u64,
    pub queue_wal: u64,
    pub node_wal: u64,
    pub peak: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftRouteStats {
    pub entries: u64,
    pub descents: u64,
    pub pages: u64,
    pub misses: u64,
    pub checks: u64,
    pub moved: u64,
    pub stages: u64,
    pub deletes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftManifestExtent {
    pub start: u32,
    pub nblocks: u32,
}
