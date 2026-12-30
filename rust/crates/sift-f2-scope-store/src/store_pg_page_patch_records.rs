//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
#[repr(C)]
pub struct PartHeaderData {
    pub magic: u32,
    pub version: u16,
    pub nsec: u16,
    pub crc32c: u32,
    pub flags: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub level: u16,
    pub ncols: u16,
    pub nrows: u64,
    pub stream_bytes: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub total_extents: u32,
    pub ninline_extents: u32,
    pub extlist_blk: u32,
    pub inline_meta_off: u32,
    pub inline_meta_len: u32,
    pub secdir_off: u32,
    pub extents_off: u32,
    pub fmt21_flags: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct BuildRange {
    pub lo: [u8; 40],
    pub id: u64,
}
