//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftSegEntry` in `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSegEntryC {
    pub r#gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

pub const SIFT_KTAB_MEAS: usize = 2;

pub const DICT_BLOCK: usize = 64;

pub const DICT_BLOCK_HEAD: usize = 4;

/// C-ABI mirror of `SiftCStrPos` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCStrPosC {
    pub next: u32,
    pub pos: u32,
    pub olen: u32,
}

/// C-ABI mirror of `SiftCGOrdHdr` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdHdrC {
    pub entries: u32,
    pub values: u32,
    pub chunks: u32,
    pub crows: u32,
    pub ngroups: u32,
    pub gcol: c_int,
    pub collid: u32,
    pub strbytes: u32,
    pub head: u32,
    pub vtotal: u32,
    pub quant: u32,
    pub strperm: bool,
    pub gbits: u8,
    pub sbits: u8,
}
