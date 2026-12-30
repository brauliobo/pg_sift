//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const OFF_REMOTE_KEY: usize = 0;

pub const OFF_REMOTE_REF: usize = 160;

pub const OFF_REMOTE_HDR: usize = 256;

pub const OFF_REMOTE_RANGES: usize = 328;

pub const OFF_REMOTE_VERIFIED_GEN: usize = 336;

pub const OFF_REMOTE_INDEX_LEVELS: usize = 344;

pub const OFF_REMOTE_PF: usize = 496;

pub const OFF_REF_FLAGS: usize = 12;

pub const OFF_HDR_HEADER_LEN: usize = 12;

pub const OFF_HDR_NRANGES: usize = 28;

pub const OFF_HDR_STREAM_LEN: usize = 32;

pub const OFF_PIN_PART: usize = 160;

pub const OFF_PIN_GDIR: usize = 480;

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
