//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftBm25` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftBm25 {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub c0: f32,
    pub c1: f32,
}

pub const SIFT_LIST_SLICE: u32 = 16;

pub const SIFT_LIST_OB_MAX: u32 = 9;

pub const SIFT_MAX_W: u32 = 64;

pub const SIFT_OR_HEAP_MIN: c_int = 8;

pub const SIFT_LIST: c_int = 1;

pub const SIFT_GROUPED: c_int = 2;

pub const SIFT_F_TF: u8 = 1;

pub const SIFT_F_POFF64: u8 = 2;

pub const SIFT_CT_AUTO: c_int = 0;

pub const SIFT_CT_ARRAY: c_int = 2;

pub const SIFT_CT_PACKED: c_int = 3;

pub const PACKED_TYPE: u32 = 0xE0;

/// C-ABI mirror of `sift_enc_opts` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEncOpts {
    pub kind: c_int,
    pub ctype: c_int,
    pub bias: f64,
    pub tf: c_int,
    pub poff64: c_int,
}
