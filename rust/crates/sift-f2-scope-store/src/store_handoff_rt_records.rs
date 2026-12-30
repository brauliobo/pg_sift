//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CMemberPostHdr {
    pub magic: u32,
    pub version: u16,
    pub _pad0: u16,
    pub nparts: u32,
    pub _pad1: u32,
    pub parts_off: u64,
    pub blocks_off: u64,
    pub _tail: u64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CMemberPostPart {
    pub part_id: u64,
    pub part_gen_hash: u64,
    pub _pad0: [u8; 16],
    pub base_granule: u32,
    pub ngranules: u32,
    pub _tail: [u8; 16],
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CScopeTrailer {
    pub magic: u32,
    pub nsec: u32,
    pub dir_off: u64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CScopeSecEntry {
    pub tag: u16,
    pub flags: u16,
    pub _pad: u32,
    pub off: u64,
    pub len: u64,
}
