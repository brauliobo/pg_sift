//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct CSiftPairCkptV2Hdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nmembers: u64,
    pub npairs: u64,
    pub nblocks: u64,
    pub blocks_off: u64,
    pub data_off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPairBlockV2 {
    pub first_member: i64,
    pub data_off: u64,
    pub data_len: u32,
    pub nmembers: u16,
    pub flags: u16,
}
