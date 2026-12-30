//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftRowPackHdr` in `src/table/f2/ffi.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRowPackHdrC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ncols: u16,
    pub rows_per_blk: u16,
    pub nblocks: u32,
    pub nrows: u32,
    pub dir_off: u32,
    pub data_off: u64,
}

/// C-ABI mirror of `SiftRowPackBlockEntry` in `src/table/f2/ffi.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRowPackBlockEntryC {
    pub off_qwords: u32,
    pub comp_len: u32,
    pub raw_len: u32,
    pub nrows: u16,
    pub codec_flags: u16,
}

/// C-ABI mirror of `SiftRowPackBlockEntryV2` in `src/table/f2/ffi.h` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRowPackBlockEntryV2C {
    pub base: SiftRowPackBlockEntryC,
    pub crc32c: u32,
}

/// C-ABI mirror of `SiftRowPackCol` in `src/table/f2/ffi.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRowPackColC {
    pub kind: u8,
    pub width: u8,
    pub pad16: u16,
    pub pad32: u32,
    pub base: i64,
}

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
