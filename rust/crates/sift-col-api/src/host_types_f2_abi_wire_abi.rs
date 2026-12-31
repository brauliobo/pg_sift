//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftColPromo` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColPromo {
    pub col: u16,
    pub kind: u8,
    pub _b3: u8,
    pub _b4: u8,
    pub orig_tag: u8,
    pub _tail: u16,
}

/// C-ABI mirror of `SiftRangeZone` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRangeZone {
    pub granule: u32,
    pub col: u16,
    pub pad: u16,
    pub type_oid: u32,
    pub nvalues: u32,
    pub min: [i64; 2],
    pub max: [i64; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSecDirEntry {
    pub tag: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub off: u64,
    pub len: u64,
}

/// C-ABI mirror of `SiftFrameRef` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFrameRef {
    pub frame: u32,
    pub row: u16,
    pub _pad: u16,
}

/// C-ABI mirror of `SiftGranuleHeader` (16 bytes before flexible `chunks[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleHeader {
    pub magic: u32,
    pub nrows: u16,
    pub nchunks: u16,
    pub _pad: [u32; 2],
}

/// C-ABI mirror of `SiftPromoPrefix` (34 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPromoPrefix {
    pub plen: u8,
    pub min_digits: u8,
    pub prefix: [u8; 32],
}

pub const SIFT_IOS_SELECTIVE: c_int = 2;

/// C-ABI mirror of `SiftExcHeader` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CExcHeader {
    pub n_entries: u16,
    pub flags: u16,
    pub payload_bytes: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CDvXmaxEntry {
    pub xmax: u32,
    pub cmax: u32,
}

pub const SIFT_MSTATS_JOINT_MAX: usize = 8;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub _pad: u32,
}
