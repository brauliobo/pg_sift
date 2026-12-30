//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftCcInfo` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCcInfo {
    pub n: u32,
    pub _pad0: u32,
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub tag: u8,
    pub inner: u8,
    pub _pad1: u16,
    pub bytes: u32,
    pub _pad2: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeyPresentHdr {
    pub mode: u16,
    pub count: u16,
    pub npresent: u32,
}
