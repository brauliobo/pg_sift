//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_VERS_V2_MAGIC: u32 = 0x4356_5232; // "CVR2"

pub const SIFT_VERS_V2_VERSION: u16 = 1;

pub const SIFT_VERS_V2_PALETTE_MAX: u32 = 65_536;

/// C-ABI mirror of `SiftRowVer` in `src/col/granule/granule.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

/// C-ABI mirror of `SiftVersV2Hdr` in `src/col/granule/part/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVersV2Hdr {
    pub magic: u32,
    pub version: u16,
    pub bit_width: u8,
    pub flags: u8,
    pub palette_n: u32,
    pub total_rows: u32,
}
