//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_FSST_CHECKPOINT_ROWS: u32 = 256;

pub const SIFT_FSST_CHECKPOINT_MAGIC: u32 = 1_179_861_840;

pub const SIFT_FSST_SLACK: u64 = 8;

pub const COLUMN_PADDING_BYTES: usize = 64;

pub const SIFT_CHUNK_GROUP_MAX: c_int = 1023;

pub const SIFT_EXC_MASKED: u16 = 1;

pub const SIFT_EXC_KINDS_PACKED: u16 = 2;

pub const SIFT_GDESC_HAS_NULLS: u16 = 4;

/// C-ABI mirror of `SiftColPromo` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPromoSpec {
    pub col: u16,
    pub kind: u8,
    pub flags: u8,
    pub param: u8,
    pub orig_tag: u8,
    pub _pad: u16,
}

const _: () = assert!(core::mem::size_of::<CPromoSpec>() == 8);
