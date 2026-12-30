//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::mem::size_of;

pub const SOURCE_ELEMENT: u8 = 2;

/// Mirror of `CStoreAttrPackInfo` (`f2_store_pg.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStoreAttrPackInfo {
    pub atttypid: u32,
    pub attlen: i16,
    pub attbyval: bool,
    pub is_num64: bool,
    pub is_bare_bytes: bool,
    pub scale: u8,
    pub pad: [u8; 2],
}

/// Mirror of `struct SiftF2Packer` (`store.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Packer {
    pub kind: c_int,
    pub scale: u8,
    pub _pad0: u8,
    pub len: i16,
    pub attr: c_int,
    pub leaf: c_int,
}

/// Mirror of `CQualInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CQualInfo {
    pub attno: i16,
    pub is_nulltest: bool,
    pub argisrow: bool,
    pub vartype: u32,
}

/// Mirror of `CSpecColInfo` (`f2_store_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSpecColInfo {
    pub attno: i16,
    pub jleaf: i16,
    pub src: u8,
    pub slot: u8,
    pub kind: u8,
    pub pad: u8,
    pub typid: u32,
    pub has_bin: bool,
    pub date_source: bool,
    pub pad2: [u8; 6],
    pub stride_us: i64,
    pub origin: i64,
}

/// Mirror of `SiftScopePlanSynopsisKey` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePlanSynopsisKey {
    pub key: i64,
    pub row_count: u64,
    pub granule_count: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CSiftScopePlanSynopsisKey>() == 24);
