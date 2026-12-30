//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[derive(Debug, Default)]
pub struct RootPeek {
    pub qblocks: u64,
    pub min_xid: u64,
    pub qhead: u32,
    pub struct_blocks: u64,
    pub struct_head: u32,
    pub root_lsn: u64,
    pub has_fence: bool,
    pub fence_epoch: u64,
    pub fence_lsn: u64,
}

#[derive(Debug, Default)]
pub struct StructHeadPeek {
    pub floor: u64,
    pub first_epoch: u64,
    pub page_lsn: u64,
    pub pflags: u16,
    pub needs_wal_live: bool,
    pub replayed: u64,
}
