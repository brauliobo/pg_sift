//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
pub struct PfBuf {
    pub stream_off: u64,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub struct PfQueued {
    pub stream_off: u64,
    pub len: u64,
    pub first_range: u32,
    pub last_range: u32,
}
