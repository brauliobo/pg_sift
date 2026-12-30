//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_DEFAULTS_MAGIC: u32 = 1_279_673_427;

pub const SIFT_DEFAULTS_VERSION: u16 = 1;

pub const SIFT_DEFAULT_FLAG_NULL: u8 = 1;

pub const SIFT_DEFAULTS_MAX_ATTNUM: u32 = 1664;

pub const SIFT_DEFAULTS_MAX_VALUE: u32 = 16_777_216;

pub const SIFT_DEFAULTS_MAX_BYTES: u64 = 67_108_864;

pub const SIFT_DEFAULTS_SHORT: c_int = 1;

pub const SIFT_DEFAULTS_TRAILING: c_int = 2;

pub const SIFT_DEFAULTS_MAGIC_BAD: c_int = 3;

pub const SIFT_DEFAULTS_VERSION_BAD: c_int = 4;

pub const SIFT_DEFAULTS_FLAGS_BAD: c_int = 5;

pub const SIFT_DEFAULTS_COUNT_BAD: c_int = 6;

pub const SIFT_DEFAULTS_CRC_BAD: c_int = 7;

pub const SIFT_DEFAULTS_ATTNUM_BAD: c_int = 8;

pub const SIFT_DEFAULTS_ORDER_BAD: c_int = 9;

pub const SIFT_DEFAULTS_KIND_BAD: c_int = 10;

pub const SIFT_DEFAULTS_VALUE_BAD: c_int = 11;

pub const SIFT_DEFAULTS_OVERLAP: c_int = 12;

pub const SIFT_DEFAULTS_PADDING_BAD: c_int = 13;

pub const SIFT_DEFAULTS_TOO_BIG: c_int = 14;

pub const SIFT_DEFAULTS_MISMATCH: c_int = 15;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDefaultsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub stamp: u32,
    pub nentries: u32,
    pub ndropped: u32,
    pub values_len: u32,
    pub reserved: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDefaultsEnt {
    pub attnum: i16,
    pub kind: u8,
    pub flags: u8,
    pub off: u32,
    pub len: u32,
    pub reserved: u32,
}
