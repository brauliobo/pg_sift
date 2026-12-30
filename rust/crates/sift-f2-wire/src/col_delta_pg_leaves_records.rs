//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CL0SlabPageData {
    pub magic: u32,
    pub flags: u16,
    pub nbatches: u16,
    pub crc32c: u32,
    pub next_blk: u32,
    pub page_rows: u16,
    pub chain_pages: u16,
    pub chain_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CL0BatchHeaderPrefix {
    pub nrows: u16,
    pub flags: u16,
    pub bytes: u32,
    pub xmin: u32,
    pub cmin: u32,
}
