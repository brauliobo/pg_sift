//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

pub const ROW_PARTS: usize = 32;

pub const ROW_STAGE: u64 = 32 * 1024;

pub const ROW_STAGE_MIN: u64 = 1024;

pub const ROW_MAX_LEVEL: u32 = 6;

pub const ROW_VALID: u8 = 1;

pub const ROW_NAN: u8 = 2;

pub const ROW_FLAGS: u8 = ROW_VALID | ROW_NAN;

pub const ROW_TAG_SHIFT: u8 = 2;

pub const ROW_HASH: usize = 6;

pub const ROW_FIXED: usize = ROW_HASH + 8;

pub const SORT_HEAD: usize = 16;

pub const AGGA_SUM_F64_ROW: i32 = 6;

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct RowHead {
    pub tag: u8,
    pub flags: u8,
    pub scale: i16,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}
