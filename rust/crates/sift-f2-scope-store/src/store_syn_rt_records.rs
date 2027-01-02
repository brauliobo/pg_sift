//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub const SIFT_F25_SCOPE_SYNOPSIS: u64 = 1u64 << 61;

pub use sift_f2_cube::abi_types_core::SiftScopeTopKDescC as CScopeTopKDesc;

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CScopeLayoutListCube {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub pad: u8,
    pub str_leaf: [u16; 3],
    pub val_leaf: [u16; 2],
    pub val_is_float: [u8; 2],
}
