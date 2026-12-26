//! C-ABI data shared by aggregate execution and `sift-ffi` (f2 preagg api).

use crate::shared::f2_storage_abi_base::CPartHeaderData;
use core::ffi::c_int;
use core::ffi::c_void;

/// C-ABI mirror of `SiftPart` (`src/col/f2/part/format.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPart {
    pub hdr: CPartHeaderData,
    pub _mid0: [u8; 16],
    pub extents: *mut c_void,
    pub _mid1: [u8; 8],
    pub header_blk: u32,
    pub _pad0: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub _mid2: [u8; 16],
    pub is_packed: bool,
    pub _pad1: [u8; 3],
    pub remote: *mut c_void,
    pub _tail: [u8; 80],
}
