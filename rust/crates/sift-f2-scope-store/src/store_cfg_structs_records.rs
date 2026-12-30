//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Debug)]
/// Exact C ABI mirror of `SiftColRel` prefix up to `scope_leaf` (188 bytes).
#[repr(C)]
pub struct CColRelScope {
    pub _pad0: [u8; 168],
    pub nscope: i32,
    pub scope_leaf: [i32; 4],
}

/// Exact C ABI mirror of `SiftScopeMeasureOption` (24 bytes).
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CScopeMeasureOption {
    pub leaf: i32,
    pub has_bins: bool,
    pub _pad: [u8; 3],
    pub cut: [f64; 2],
}

#[derive(Debug)]
/// Exact C ABI mirror of `SiftPreaggCubeDesc` (152 bytes).
#[repr(C, align(8))]
pub struct CPreaggCubeDesc {
    pub ndims: u8,
    pub _pad0: [u8; 2],
    pub flags: u8,
    pub _pad1: [u8; 12],
    pub dim_leaf: [i16; 16],
    pub dim_kind: [u8; 16],
    pub _pad2: [u8; 88],
}

#[derive(Debug)]
/// Exact C ABI mirror of `SiftPreaggPart` header + cubes prefix.
#[repr(C)]
pub struct CPreaggCubesPrefix {
    pub _pad0: [u8; 8],
    pub hdr_pad: [u8; 32],
    pub cube: [CPreaggCubeDesc; 48],
}
