//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, Default)]
pub struct CDualExclCand {
    pub leaf: i16,
    pub is_ts: bool,
    pub pad: [u8; 5],
    pub nrows: u64,
    pub nnull: u64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CPartRunSlot {
    pub part_gen: u64,
    pub slot_idx: u32,
    pub phys_first: u32,
    pub ng: u32,
    pub pad: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CParBudgetOut {
    pub found: bool,
    pub pad: [u8; 3],
    pub nworkers: i32,
    pub handoff_bytes: u64,
    pub merge_handoff_bytes: u64,
    pub share: usize,
    pub merge_share: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCowBlockRef {
    pub header_blk: u32,
    pub pad: u32,
    pub part_gen: u64,
}

#[derive(Debug)]
pub struct SiftRsF2bBtreeMemoPutArgs {
    pub slot: u32,
    pub index_oid: u32,
    pub index_hash: u32,
    pub btree_hash: u32,
    pub rel_oid: u32,
    pub member: i16,
    pub key: i16,
    pub btree_oid: u32,
}

#[derive(Debug)]
pub struct SiftRsF2bFindDupHopArgs {
    pub r0: u32,
    pub a0: i16,
    pub b0: i16,
    pub r1: u32,
    pub a1: i16,
    pub b1: i16,
    pub r2: u32,
    pub a2: i16,
    pub b2: i16,
}
