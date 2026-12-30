//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub const BRIDGE_MAX_OLD: usize = 32;

pub const BRIDGE_MAX_NEW: usize = 8;

/// Exact C ABI mirror of `F2bBridgeRecord` (408 bytes).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct CBridgeRecord {
    pub part_id: u64,
    pub old_gens: [u64; BRIDGE_MAX_OLD],
    pub new_gens: [u64; BRIDGE_MAX_NEW],
    pub new_sigs: [u64; BRIDGE_MAX_NEW],
    pub handle: u32,
    pub nold: u32,
    pub nnew: u32,
    pub found: bool,
}

/// Exact C ABI mirror of `F2bPlanPartition` (16 bytes).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct CPlanPartition {
    pub part_id: u64,
    pub nparts: u32,
    pub has_col_delta: bool,
}
