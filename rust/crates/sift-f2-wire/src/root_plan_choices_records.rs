//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const ENC_SLOTS: usize = 27;

pub const TIER_SLOTS: usize = sift_host::pg_consts_shared::SIFT_TIER_COLD_L2 as usize + 1;

#[derive(Debug)]
pub struct SecRow {
    pub choice: &'static str,
    pub why: &'static str,
    pub tags: &'static [u16],
}

#[derive(Clone, Debug)]
pub struct ColTally {
    pub chunks: u64,
    pub bytes: u64,
    pub enc: [u64; ENC_SLOTS],
}

impl Default for ColTally {
    fn default() -> Self {
        Self { chunks: 0, bytes: 0, enc: [0; ENC_SLOTS] }
    }
}

#[derive(Debug, Default)]
pub struct Tally {
    pub parts: i32,
    pub remote: i32,
    pub slab_partitions: i32,
    pub with_dv: i32,
    pub tier: [i32; TIER_SLOTS],
    pub rows: u64,
    pub dead: u64,
    pub bytes: u64,
    pub granules: u64,
    pub remote_bytes: u64,
    pub sec_parts: [i32; 13],
    pub sec_bytes: [u64; 13],
    pub cols: Vec<ColTally>,
}
