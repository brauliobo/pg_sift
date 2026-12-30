//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

pub const DICT_PLAIN: u32 = 0;

pub const DICT_STRS: u32 = 1;

pub const DICT_LOOKUP: u32 = 2;

pub const DICT_BLOCKS: u32 = 3;

pub const DICT_LOOKUP_COUNT: u32 = 4;

pub const DICT_HASHED: u32 = 0x10;

pub const DICT_PERM_PACKED: u32 = 0x20;

pub const DICT_FLAGS: u32 = DICT_HASHED | DICT_PERM_PACKED;

pub const DICT_HEAD: usize = 8;

pub const DICT_HEAD_LOOKUP: usize = 16;

pub const DICT_TSIG_MAGIC: u32 = 0x4749_5354;

pub const DICT_TSIG_LO_LG: u32 = 8;

pub const DICT_TSIG_HI_LG: u32 = 14;

/// C-ABI mirror of `SiftCcPolicy` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCcPolicyC {
    pub mode: u8,
    pub alg: u8,
    pub level: u8,
    pub explicit_encs: u8,
    pub encs: u16,
    pub fast_decode: u8,
}

/// C-ABI mirror of `SiftCcScanSum` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCcScanSumC {
    pub n: u64,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}
