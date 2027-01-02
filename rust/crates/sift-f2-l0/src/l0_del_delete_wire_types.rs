//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub use sift_abi::ffi::CSiftTidHashHdr as CTidHashHdr;

/// C-ABI mirror of `SiftCdRemap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCdRemap {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row: u16,
    pub _pad: [u8; 18],
}

const _: () = assert!(core::mem::size_of::<CCdRemap>() == 32);
