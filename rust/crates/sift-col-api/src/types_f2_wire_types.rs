//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// Candidate descriptor for `pair_index` (`col/scope/decl.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPairBtreeCand {
    pub oid: u32,
    pub ok: bool,
    pub named: bool,
    pub has_pred: bool,
    pub is_unique: bool,
}

/// C-ABI mirror of `SiftAuxBudget` (48 bytes opaque).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CAuxBudget {
    pub raw: [u64; 6],
}

/// C-ABI mirror of `SiftCcPolicy` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CCcPolicy {
    pub mode: u8,
    pub alg: u8,
    pub level: u8,
    pub explicit_encs: u8,
    pub encs: u16,
    pub fast_decode: u8,
    pub _pad: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartColIdentity {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}

/// C-ABI mirror of `SiftBlockReq` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlockReq {
    pub blkno: u32,
    pub logical_page: u32,
    pub slice_first: u32,
    pub slice_count: u16,
    pub tag: u16,
}

/// C-ABI mirror of `SiftCopySlice` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCopySlice {
    pub page_off: u16,
    pub len: u16,
    pub dst_off: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJournalIdentity {
    pub status: c_int,
    pub attnum: i16,
    pub unique_oid: u32,
    pub bound_attnum: i16,
}

pub const SIFT_PREAGG_MAX_RLEAVES: usize = 16;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDictsEntry {
    pub col: u16,
    pub nchunks: u16,
    pub n: u32,
    pub off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTidIndexEntry {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
}
