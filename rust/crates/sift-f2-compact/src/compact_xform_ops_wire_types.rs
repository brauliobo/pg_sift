//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftLineageLogHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageLogHdr {
    pub magic: u32,
    pub version: u16,
    pub nevents: u16,
    pub next_seq: u64,
}

/// C-ABI mirror of `SiftLineageEventHdr` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageEventHdr {
    pub seq: u64,
    pub base_manifest_version: u64,
    pub part_id: u64,
    pub flags: u32,
    pub nold: u16,
    pub nnew: u16,
    pub nmap: u16,
    pub nfolded_del: u16,
    pub nfolded_upd: u16,
    pub pad: u16,
}

const _: () = assert!(core::mem::size_of::<CSiftLineageLogHdr>() == 16);

const _: () = assert!(core::mem::size_of::<CSiftLineageEventHdr>() == 40);
