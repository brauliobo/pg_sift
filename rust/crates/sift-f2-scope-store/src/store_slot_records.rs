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
