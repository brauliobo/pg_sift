//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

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
