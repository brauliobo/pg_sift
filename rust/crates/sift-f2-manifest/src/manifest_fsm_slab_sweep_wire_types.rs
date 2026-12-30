//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRsEmptyDropOut {
    pub accepted: bool,
    pub at_end: bool,
    pub clear_chain_flag: bool,
    pub _pad: u8,
    pub new_hw: u32,
    pub nblocks: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRsSuffixTrimOut {
    pub accepted: bool,
    pub at_end: bool,
    pub _pad: [u8; 2],
    pub new_hw: u32,
    pub trim_start: u32,
    pub trim_nblocks: u32,
}
