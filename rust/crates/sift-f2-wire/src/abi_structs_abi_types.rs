//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftDerivedListHdr` (`src/col/f2/ffi.h`, 168 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub _mid: [u8; 148],
    pub preagg_off: u32,
    pub preagg_len: u32,
    pub _tail: u32,
}

/// C-ABI mirror of `SiftPreaggSecHdr` (`src/col/f2/preagg/v2.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub cubes_off: u64,
    pub dist_off: u64,
}

/// C-ABI mirror of `SiftTransformEvent` (`src/col/f2/journal.h`, 80 bytes).
pub use crate::transform_log::SiftTransformEvent as CSiftTransformEvent;

/// C-ABI mirror of `SiftTransformState` (`src/col/f2/journal.h`, 48 bytes).
pub use crate::transform_log::SiftTransformState as CSiftTransformState;

/// C-ABI mirror of `SiftCompactLineageSrc` (`src/col/f2/f2.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftCompactLineageSrc {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub live_rows: u64,
    pub ndead: u32,
    pub ngranules: u32,
    pub flags: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftCompactLineageGran` (`src/col/f2/f2.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftCompactLineageGran {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<CSiftDerivedListHdr>() == 168);
const _: () = assert!(core::mem::size_of::<CSiftPreaggSecHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageSrc>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageGran>() == 16);

pub use sift_abi::ffi::CByteRange as CSiftByteRange;
