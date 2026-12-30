//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftConnGen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftConnGenC {
    pub lineage: u64,
    pub records: u64,
    pub trim: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftDirPart` (`src/core/f1/dirchain/dirchain.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirPartC {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; 40],
}

pub const MAINT_HALF: f64 = 0.5;

pub const SIFT_TOMB_DELETE: c_int = 1;

pub const SIFT_TOMB_TAG_MAX: u32 = 16_383;

pub const SIFT_PJ_TAG_WORDS: usize = 4;

pub const SIFT_PAGG_MAX_DIMS: usize = 16;

pub const SIFT_PAGG_MAX_ROLLUPS: usize = 8;

/// C-ABI mirror of `SiftColSBRef` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColSBRefC {
    pub id: u32,
    pub nrows: u32,
    pub off: u64,
    pub rank_base: u64,
    pub len: u32,
    pub pad: u32,
}

pub const SIFT_COL_CUT_MAX: usize = 4;

pub const SIFT_PAGG_MAX_RDIMS: usize = 6;

/// C-ABI mirror of `SetsLeaf` / `RunsLeaf` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SetsLeafC {
    pub leaf: u32,
    pub flags: u32,
    pub dir_off: u64,
    pub bytes: u64,
}

/// C-ABI mirror of `VersUnit` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct VersUnitC {
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
    pub flags: u32,
    pub off: u64,
    pub xlen: u32,
    pub clen: u32,
}

/// C-ABI mirror of `SuperHeader` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SuperHeaderC {
    pub magic: u32,
    pub fan: u32,
    pub nsu: u32,
    pub nleaf: u32,
    pub cubedir_off: u64,
    pub cube_bytes: u64,
}

/// C-ABI mirror of `SiftSectionRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSectionRefC {
    pub off: u64,
    pub len: u64,
}

pub const SIFT_CGORD_CAP: usize = 1032;
