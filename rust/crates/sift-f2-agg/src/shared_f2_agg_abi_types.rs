//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const INT4_LESS_OP: u32 = 97;

pub const SIFT_MEM_GEN_BLOCK: usize = 65536;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapReqLeaf {
    pub raw_leaf: c_int,
    pub is_str: bool,
    pub month_inv: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapReqBind {
    pub dim: c_int,
    pub phys_leaf: c_int,
    pub is_month: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAttrKey {
    pub req_idx: c_int,
    pub slot: c_int,
}

/// C-ABI mirror of `UnDictPairSlot` (`src/col/f2/agg/unnest/dict_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CUnDictPairSlot {
    pub attr_val: u64,
    pub dict_code: u32,
    pub dim_row: u32,
    pub multi: u8,
    pub used: u8,
}
