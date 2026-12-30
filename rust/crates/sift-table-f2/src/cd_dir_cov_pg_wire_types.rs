//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftColDeltaDirHdr` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub part_id: u32,
    pub nentries: u32,
    pub total_delta_pages: u32,
    pub next_dir_blk: u32,
    pub chain_mask: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaDirHdr>() == 48);

/// C-ABI mirror of `SiftCdCovHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCdCovHdr {
    pub magic: u32,
    pub ncov: u32,
    pub cov_crc: u32,
    pub flags: u32,
}
