//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

/// Exact C ABI mirror of `SiftF2CachedSlabRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CCachedSlabRef {
    pub part_id: u64,
    pub slab_blk: u32,
    pub is_href: bool,
    pub _pad: [u8; 3],
}

/// Exact C ABI mirror of `SiftF2ScopeAdded` (24 bytes, align 8).
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CScopeAdded {
    pub _pad0: [u64; 2],
    pub row: u32,
    pub _pad1: u32,
}
