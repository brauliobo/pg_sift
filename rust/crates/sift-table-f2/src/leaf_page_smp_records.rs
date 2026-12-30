//! Pure-Rust data records and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_F2_GATE_BITMAP_VIEW: c_int = 32;

pub const SIFT_COLTAG_WIDE_RAW: u8 = 253;

#[derive(Debug)]
#[repr(C)]
pub struct BlobRefHdr {
    pub magic: u32,
    pub raw_len: u32,
    pub stored_len: u32,
    pub crc32c: u32,
    pub flags: u16,
    pub nextents: u16,
    pub pad: u32,
    pub page_gen: u64,
}

#[derive(Debug)]
pub struct SpillCtx<V> {
    pub vals: Vec<V>,
    pub next_gen: u64,
    pub npages: u64,
}

#[derive(Debug)]
pub struct GranuleHdrPrefix {
    pub _pad: [u8; 4],
    pub nrows: u16,
    pub nchunks: u16,
}
