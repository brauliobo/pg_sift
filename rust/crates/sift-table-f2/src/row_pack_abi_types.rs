//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

/// C-ABI mirrors of `SiftRowPack*` in `src/table/f2/ffi.h`.
pub use crate::row::pack::{
    SiftRowPackBlockEntry as SiftRowPackBlockEntryC, SiftRowPackBlockEntryV2 as SiftRowPackBlockEntryV2C,
    SiftRowPackCol as SiftRowPackColC, SiftRowPackHdr as SiftRowPackHdrC,
};

/// C-ABI mirror of `SiftRowPackBlk` in `src/table/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowPackBlkC {
    pub nrows: u32,
    pub len: u32,
    pub ncols: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftRowPackCell` enum in `src/table/f2/ffi.h`.
#[repr(i32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftRowPackCellC {
    Null = 0,
    Value = 1,
    External = 2,
}
