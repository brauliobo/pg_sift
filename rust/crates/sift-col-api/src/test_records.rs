//! Pure-Rust data records and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CdictCacheStatsC {
    pub loads: i64,
    pub hits: i64,
    pub head_loads: i64,
    pub head_hits: i64,
    pub zone_loads: i64,
    pub zone_hits: i64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct StreamDictStatsC {
    pub parsed: i64,
    pub live: i64,
    pub peak: i64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct ParticipantC {
    pub n: [i64; 64],
    pub sum: [i64; 64],
    pub batches: i64,
    pub runs: i64,
}
