//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybFillStep {
    pub gran_idx: u32,
    pub _pad: u32,
    pub out_off: usize,
    pub in_rec_off: usize,
    pub copy_len: usize,
    pub zero_len: usize,
}

/// C-ABI mirror of `SiftDerivedListHdr` (prefix + full 64 bytes? Wait — check via opaque bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybXidOut {
    pub all_frozen: bool,
    pub single_xact: bool,
    pub _pad: [u8; 2],
    pub lo_xid: u32,
    pub hi_xid: u32,
    pub single_cmin: u32,
}
