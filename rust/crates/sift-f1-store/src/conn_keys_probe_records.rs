//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const KEYS_DENSE_SLOTS: u64 = 64;

pub const PROBE_SEEN_MAX: usize = 1usize << 18;

#[derive(Debug)]
pub enum KeySetData {
    Dense {
        lo: i64,
        slots: u64,
        bits: Vec<u64>,
        twice: Vec<u64>,
    },
    Sorted {
        keys: Vec<i64>,
        again: Vec<bool>,
    },
}

#[derive(Debug)]
pub struct KeySetState {
    pub data: KeySetData,
}

#[derive(Debug)]
pub struct KeyStats {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}

#[derive(Debug)]
pub struct DenseFill {
    pub lo: i64,
    pub words: usize,
    pub bits: Vec<u64>,
    pub twice: Vec<u64>,
}
