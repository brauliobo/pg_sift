//! Pure-Rust C-ABI value structs for aggregate scan/delta statistics (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggFoldCol {
    pub attno: c_int,
    pub leaf: c_int,
    pub cls: u32,
    pub scale: c_int,
}
