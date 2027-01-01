//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

/// Exact C ABI mirror of `SiftScopePartMapEntry` (16 bytes).
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}
