//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHybridRow {
    pub key: u64,
    pub score: f32,
    pub value_at: usize,
    pub need_heap: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CHybridParTotals {
    pub chunks: u64,
    pub bridge_tids: u64,
    pub grans_seen: u64,
    pub grans_skipped: u64,
    pub rows_agg: u64,
    pub heap_vet_rows: u64,
    pub workers_ran: u64,
}
