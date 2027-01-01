//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

/// FFI mirror of `ImpactPartInfo`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ImpactPartInfoC {
    pub part_gen: u64,
    pub ngranules: u32,
    pub dirty_granules: u32,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub has_col_delta: bool,
    pub pad: [u8; 7],
}
