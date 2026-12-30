//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
#[repr(C)]
pub struct RsWbufHint {
    pub seg_gen: u64,
    pub format: u16,
    pub hdr: u32,
    pub tail: [u32; 8],
    pub has_bm25_64bit: bool,
    pub bm25_64bit: bool,
}

#[derive(Debug)]
pub struct OpenLane {
    pub generation: u64,
    pub header: u64,
    pub format: u64,
}

#[derive(Debug)]
pub struct LockTail {
    pub buffer: i64,
    pub lane: i64,
}

#[derive(Debug)]
pub struct LinkLane {
    pub crossed: bool,
    pub buffer: i64,
}
