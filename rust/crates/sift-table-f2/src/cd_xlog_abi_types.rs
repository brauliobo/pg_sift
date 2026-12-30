//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftXlCdAppend` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXlCdAppend {
    pub nbytes: u32,
    pub nentries: u16,
    pub page_flags: u16,
    pub dir_flags: u16,
    pub pad: u16,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub pad2: u32,
    pub part_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}

const _: () = assert!(size_of::<CSiftXlCdAppend>() == 72);

/// C-ABI mirror of `SiftXlCddirAppend` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXlCddirAppend {
    pub min_xid: u64,
    pub max_xid: u64,
    pub prev_total_delta_pages: u32,
    pub nentries: u16,
    pub flags: u16,
}

const _: () = assert!(size_of::<CSiftXlCddirAppend>() == 24);

/// C-ABI mirror of `SiftXlCddirNewHdr` (24 bytes; legacy prefix-less = 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXlCddirNewHdr {
    pub page_gen: u64,
    pub part_id: u32,
    pub next_dir_blk: u32,
    pub prefix: u64,
}

const _: () = assert!(core::mem::offset_of!(CSiftXlCddirNewHdr, prefix) == 16);

/// C-ABI mirror of `SiftColDeltaAnchor` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaAnchor>() == 32);
