//! Pure-Rust C-ABI value structs for Format 1 columnar host types (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftCSuperLeaf` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCSuperLeafC {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub nvals: u32,
    pub sum_lo: u64,
    pub sum_hi: u64,
    pub sumsq_lo: u64,
    pub sumsq_hi: u64,
    pub flags: u32,
    pub zflags: u32,
}

/// C-ABI `SiftDvDesc` matching `src/core/f1/tomb/tomb.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftDvDesc {
    pub part: u32,
    pub row_lo: u32,
    pub count: u32,
    pub span: u32,
}
