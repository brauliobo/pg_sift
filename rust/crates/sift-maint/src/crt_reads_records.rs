//! Pure-Rust data records and constants extracted from `sift-pg-runtime` (`#![forbid(unsafe_code)]`).

pub const SCANS_EXACT: u64 = 64;

pub const SIFT_META_READS: usize = 3;

pub const SIFT_READ_WBUF: i32 = 0;

pub const SIFT_READ_MARKS: i32 = 1;

pub const SIFT_READ_SCANS: i32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CMetaReads {
    pub gen_id: u64,
    pub paid: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Pending {
    pub index: u32,
    pub kind: i32,
    pub gen_id: u64,
    pub paid: u64,
}

#[derive(Debug)]
pub struct ReadsState {
    pub pending: Vec<Pending>,
    pub marked_here: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CReadsPendingItem {
    pub kind: i32,
    pub gen_id: u64,
    pub paid: u64,
}
