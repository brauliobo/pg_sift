//! Pure-Rust C-ABI value structs for Sift engine metadata (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftCpu` in `src/core/cpu.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCpu {
    pub flags: u32,
    pub detected: c_int,
    pub active: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CMetaPeek {
    pub status: u32,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}

/// C-ABI mirror of `SiftSpoolPool` in `src/core/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSpoolPool {
    pub budget: usize,
    pub used: usize,
}

/// C-ABI mirror of `SiftSpoolRef` in `src/core/spool.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSpoolRef {
    pub len: u64,
    pub mem: u64,
    pub first: usize,
}

/// Columnar row locator (`src/core/span.h` `SiftTidRowLoc`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiftTidRowLoc {
    pub local_g: u32,
    pub part_slot: u16,
    pub row_ord: u16,
}

/// Pending score / rowloc entry (`src/core/span.h` `SiftTidBridgePending`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftTidBridgePending {
    pub key: u64,
    pub loc: SiftTidRowLoc,
    pub score: f32,
    pub seq: u32,
    pub has: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftLive2HeaderData` in `src/core/f1/page.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLive2HeaderDataC {
    pub nsb: u32,
    pub ndead: u32,
    pub dead_dl: u64,
    pub nslots: u32,
    pub tbl_ndead: u32,
    pub reg_off: u64,
    pub rows_off: u64,
    pub tbl_off: u64,
}

/// C-ABI mirror of `SiftLive2BoundsHdr` in `src/core/f1/page.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftLive2BoundsHdrC {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSrRange {
    pub off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSegEntry {
    pub gen_id: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}
