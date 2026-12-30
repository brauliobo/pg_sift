//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

pub const SIFT_CGORD_MAGIC: u32 = 0x4447_4F43;

pub const SIFT_CGORD_VERSION: u32 = 1;

pub const SIFT_CGORD_VERSION_GROUP: u32 = 2;

pub const SIFT_CGORD_VERSION_TEXT: u32 = 3;

pub const SIFT_CGORD_VERSION_COMPACT: u32 = 4;

pub const SIFT_CGORD_VERSION_TEXTPERM: u32 = 5;

pub const SIFT_CGORD_VERSION_GROUPQ: u32 = 6;

pub const SIFT_CGORD_GAPS: u32 = 1;

pub const SIFT_CGORD_COMPACT: u32 = 2;

pub const SIFT_CGORD_TIES: u32 = 4;

pub const SIFT_CGORD_ROWS: u32 = 1024;

pub const SIFT_CGORD_ROWS_FINE: u32 = 512;

pub const SIFT_CGORD_HDR: u64 = 32;

pub const SIFT_CGORD_DIRENT: u64 = 24;

pub const SIFT_CGORD_GRPENT: u64 = 24;

pub const SIFT_CGORD_STR_BLK: u32 = 16;

pub const SIFT_CGORD_STR_MAX: usize = 256;

pub const SIFT_CGORD_ENDS: u32 = 4096;

pub const SIFT_CGORD_RUNS_SHIFT: u32 = 16;

/// C-ABI mirror of `SiftCGOrdGrpRun` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdGrpRunC {
    pub vnext: u32,
    pub nnext: u32,
    pub prev: i64,
    pub started: bool,
}
