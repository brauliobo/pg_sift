//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CJrnlCoversInfo {
    pub index_ready: bool,
    pub indisvalid: bool,
    pub indislive: bool,
    pub is_col_index: bool,
    pub is_partial: bool,
    pub jrnl_on: bool,
    pub format_major: u16,
    pub track_ctid: bool,
    pub key_not_null_validated: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParentKey {
    pub table: u32,
    pub att: i16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVxidConflict {
    pub pid: c_int,
    pub proc_number: c_int,
    pub local_xid: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanKeyView {
    pub sk_flags: c_int,
    pub sk_attno: i16,
    pub sk_strategy: u16,
    pub sk_subtype: u32,
    pub sk_collation: u32,
    pub sk_argument: usize,
    pub coltype: u32,
    pub argtype: u32,
    pub typmod: i32,
    pub att_typmod: i32,
    pub is_range_type: bool,
}
