//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeCowSpan {
    pub off: u64,
    pub len: u64,
    pub part_gen: u64,
    pub part_bytes: u64,
    pub header_blk: u32,
    pub crc: u32,
    pub tag: u16,
    pub pad: u16,
    pub part_off: u32,
    pub part_slot: u32,
    pub part_len: u32,
}

/// Exact C ABI header of `ScopeCowDir` (16 bytes, followed by `n` `CScopeCowSpan`s).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeCowDir {
    pub len: u64,
    pub n: u32,
    pub version: u32,
}
