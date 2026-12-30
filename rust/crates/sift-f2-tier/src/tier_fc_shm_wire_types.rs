//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `FcSlot` (`src/col/f2/tier/filecache.c`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFcSlot {
    pub dir_hash: u64,
    pub hash_hi: u64,
    pub hash_lo: u64,
    pub idx: u32,
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
    pub pad0: u32,
    pub tick: u64,
    pub refcount: u32,
    pub state: u8,
    pub dir_id: u8,
    pub pad: [u8; 2],
}

const _: () = assert!(size_of::<CFcSlot>() == 64);
