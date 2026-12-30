//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[derive(Debug, Copy, Clone, Default)]
pub struct LaneState {
    pub done: usize,
    pub slab_full: bool,
    pub pd_full: bool,
    pub href: bool,
}

#[derive(Debug)]
#[repr(C)]
pub struct ShardDirFull {
    pub dir_magic: u32,
    pub nshards: u16,
    pub dir_flags: u16,
    pub dir_gen: u64,
    pub draining_slab_blk: u32,
    pub pad: u32,
    pub slab_tail: [u32; 8],
    pub slab_pages: [u16; 8],
    pub slab_rows: [u32; 8],
    pub pd_tail: [u32; 8],
    pub pd_pages: [u16; 8],
}
