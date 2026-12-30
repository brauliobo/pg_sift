//! Pure-Rust data records and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

pub const SIFT_COMPAT_NATIVE_STRINGS: u64 = 64;

pub const SIFT_COLID_HEADERLESS: u8 = 1 << 0;

pub const AT_ADD_COLUMN: u32 = 1;

pub const DDL_AT_REMOVE_NOT_NULL: u32 = 2;

pub const AT_REMOVE_COLUMN: u32 = 3;

pub const DDL_AT_REMOVE_CONSTRAINT: u32 = 4;

pub const AT_ALTER_COLUMN_TYPE: u32 = 5;

pub const AT_SET_TABLESPACE: u32 = 6;

pub const AT_SET_LOGGED: u32 = 7;

pub const AT_SET_UNLOGGED: u32 = 8;

pub const AT_SET_ACCESS_METHOD: u32 = 9;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftPartColIdentity {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}
