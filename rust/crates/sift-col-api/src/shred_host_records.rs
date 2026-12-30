//! Pure-Rust data records and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_SHRED_RECHECK_ELEMS: u32 = 16_777_216;

pub const SIFT_SHRED_RECHECK_BYTES: u32 = 268_435_456;

pub const SIFT_COL_PRESENT_NONE: c_int = 1;

pub const JENTRY_OFFLENMASK: u32 = 0x0FFF_FFFF;

pub const JENTRY_TYPEMASK: u32 = 0x7000_0000;

pub const JENTRY_HAS_OFF: u32 = 0x8000_0000;

pub const JENTRY_ISSTRING: u32 = 0x0000_0000;

pub const JENTRY_ISNUMERIC: u32 = 0x1000_0000;

pub const JENTRY_ISBOOL_FALSE: u32 = 0x2000_0000;

pub const JENTRY_ISBOOL_TRUE: u32 = 0x3000_0000;

pub const JENTRY_ISNULL: u32 = 0x4000_0000;

pub const JENTRY_ISCONTAINER: u32 = 0x5000_0000;

pub const JB_CMASK: u32 = 0x0FFF_FFFF;

pub const JB_FSCALAR: u32 = 0x1000_0000;

pub const JB_FOBJECT: u32 = 0x2000_0000;

pub const JB_FARRAY: u32 = 0x4000_0000;

pub const JBV_ARRAY: c_int = 0x10;

pub const JBV_OBJECT: c_int = 0x11;

pub const JBI_ARRAY_START: u8 = 0;

pub const JBI_ARRAY_ELEM: u8 = 1;

pub const JBI_OBJECT_START: u8 = 2;

pub const JBI_OBJECT_KEY: u8 = 3;

pub const JBI_OBJECT_VALUE: u8 = 4;
