//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, Default)]
pub struct CdPageInfo {
    pub layout_ok: bool,
    pub pt: u16,
    pub fl: u8,
    pub used: u32,
    pub sum_ok: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CdPageOpaqueLsn {
    pub part_id: u32,
    pub part_gen: u64,
    pub lsn: u64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CdPartMapMeta {
    pub part_gen: u64,
    pub ndirty_granules: u32,
    pub bytes: usize,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CdAttrFlags {
    pub hot_blocking: bool,
    pub summarized: bool,
    pub protected: bool,
}
