//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftMaintCleanStamp` (`src/core/maint/ffi.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMaintCleanStamp {
    pub db: u32,
    pub spc: u32,
    pub relnum: u32,
    pub high_water: u32,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub reusable_blocks: u64,
    pub hot_cut: i64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub meta_free: u32,
    pub has_hot_parts: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CSiftMaintCleanStamp>() == 80);
