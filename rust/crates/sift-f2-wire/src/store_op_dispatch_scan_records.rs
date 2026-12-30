//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// Full mirror of `SiftParPartRef` (`src/core/f2/ffi.h`, 456 bytes).
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CParPartRefFull {
    pub _hdr: [u8; 16],
    pub _desc: [u8; 312],
    pub part_id: u64,
    pub manifest_gen: u64,
    pub manifest_ver: u64,
    pub col_delta: [u64; 4],
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub g_base: u32,
    pub entry_flags: u32,
    pub manifest_blk: u32,
    pub l0_head: u32,
    pub pd_head: u32,
    pub key_lo: [u8; 40],
    pub cd_view_off: u32,
}
