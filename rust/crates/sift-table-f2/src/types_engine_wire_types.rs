//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const META_NEXT_VB: usize = 40;

pub const NSEGS: usize = 708;

pub const VERSION: usize = 704;

pub const CXT: usize = 8;

pub const OPTS: usize = 536;

pub const RELID: usize = 0;

pub const RELNUMBER: usize = 4;

pub const TOMB: usize = 56;

pub const HTUP_SELF: usize = 4;

pub const HTUP_TABLE_OID: usize = 12;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1IndexDelItem {
    pub key: u64,
    pub id: c_int,
    pub freespace: c_int,
    pub knowndeletable: bool,
    pub _pad: [u8; 7],
}
