//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftCfKind` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftCfKind {
    None = 0,
    All = 1,
    Range = 2,
    NRange = 3,
    Set = 4,
    NSet = 5,
    Member = 6,
}

/// C-ABI mirror of `SiftCfBounds` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCfBounds {
    pub known: bool,
    pub vmin: i64,
    pub vmax: i64,
}
