//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRemoteIdxEntry {
    pub first_off: u64,
    pub last_end: u64,
    pub blk_off: u64,
    pub blk_len: u32,
    pub blk_crc32c: u32,
}

const _: () = assert!(size_of::<CRemoteIdxEntry>() == 32);

/// C-ABI mirror of `SiftRemoteRootMeta` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRemoteRootMeta {
    pub magic: u32,
    pub index_levels: u16,
    pub pad: u16,
    pub nentries: u32,
    pub entries_crc32c: u32,
    pub idx_off: u64,
    pub idx_len: u64,
}

const _: () = assert!(size_of::<CRemoteRootMeta>() == 32);

/// C-ABI mirror of `SiftTierReadStage` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTierReadStage {
    pub _a: u64,
    pub _b: u64,
    pub had_miss: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CTierReadStage>() == 24);
