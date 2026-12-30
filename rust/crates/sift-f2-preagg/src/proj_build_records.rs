//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub const SPR_KEY: u8 = 0;

pub const SPR_INCLUDE: u8 = 1;

pub const STORE_OFF_HINTS: usize = 216;

pub const STORE_OFF_SCALES: usize = 224;

pub const PARTSPEC_OFF_NCOLS: usize = 0;

pub const PARTSPEC_OFF_KINDS: usize = 8;

pub const PARTSPEC_OFF_NSORT: usize = 16;

pub const PARTSPEC_OFF_SORT_COLS: usize = 24;

pub const PARTSPEC_OFF_SORT_FLAGS: usize = 32;

pub const PARTSPEC_OFF_HINTS: usize = 56;

pub const PARTSPEC_OFF_SCALES: usize = 64;

pub const PROJ_PARTSPEC_SIZE: usize = 2536;

pub const PROJ_PARTSPEC_OFF_NLAY: usize = 176;

pub const PROJ_PARTSPEC_OFF_LAY: usize = 180;

pub const PROJ_PARTSPEC_OFF_KINDS: usize = 1740;

pub const PROJ_PARTSPEC_OFF_HINTS: usize = 2260;

pub const PROJ_PARTSPEC_OFF_SCALES: usize = 2390;

pub const PROJ_PARTSPEC_OFF_SORT: usize = 2520;

/// C-ABI mirror of `SiftProjLayoutCol` in `src/col/f2/proj/proj.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftProjLayoutCol {
    pub role: u8,
    pub kind: u32,
    pub leaf: i16,
}
