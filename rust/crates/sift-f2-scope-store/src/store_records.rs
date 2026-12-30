//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
/// Prefix of `SiftDerivedBuild` up to `cow_clean` at offset 361.
#[repr(C)]
pub struct CDerivedBuildCow {
    pub _pad: [u8; 361],
    pub cow_clean: bool,
}

/// Exact C ABI mirror of `SiftScopePartMapEntry` (16 bytes).
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// Exact C ABI mirror of `SiftScopeGranSource` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeGranSource {
    pub raw: [u64; 8],
}
