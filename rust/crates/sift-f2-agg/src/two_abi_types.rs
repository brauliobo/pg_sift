//! Pure-Rust C-ABI value structs for Format 2 two-stage aggregate execution (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoReqAttr {
    pub raw_leaf: c_int,
    pub is_str: bool,
    pub _pad: [u8; 3],
    pub typid: u32,
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoKeyValue {
    pub words: [u64; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoPullProgress {
    pub grans0: u64,
    pub used_fallback: bool,
    pub gran_bailed: bool,
    pub _pad: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoUnCol {
    pub leaf: c_int,
    pub _pad0: [u8; 4],
    pub month: bool,
    pub json: bool,
    pub jtype: bool,
    pub _pad1: [u8; 25],
    pub member: bool,
    pub _pad2: [u8; 35],
    pub mask: c_int,
    pub _pad3: [u8; 28],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggElemEnum {
    pub hash: [u64; 4],
    pub cnt: [u32; 4],
}

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggFamilyCubeMeta {
    pub _pad0: [u8; 6],
    pub cal_transforms: u16,
    pub _pad1: [u64; 8],
}
