//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct RollupDoneC {
    pub index: u32,
    pub _pad0: u32,
    pub seg_gen: u64,
    pub hash: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct RollupReqC {
    pub db: u32,
    pub index: u32,
    pub seg_gen: u64,
    pub hash: u32,
    pub units: u32,
    pub busy: bool,
    pub _pad: [u8; 7],
    pub at: i64,
}
