//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[derive(Debug, Copy, Clone, Default)]
pub struct LaneState {
    pub done: usize,
    pub slab_full: bool,
    pub pd_full: bool,
    pub href: bool,
}
