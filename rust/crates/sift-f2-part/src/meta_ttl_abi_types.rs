//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_TTL_KEEP: i32 = 0;

pub const SIFT_TTL_NO_BOUNDS: i32 = 3;

/// C-ABI mirror of `SiftPartDesc` (312 bytes) matching `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartDescC {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub _tail: [u8; 72],
}

const _: () = assert!(core::mem::size_of::<SiftPartDescC>() == 312);
