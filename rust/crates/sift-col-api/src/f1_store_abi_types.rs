//! Pure-Rust C-ABI value structs for Format 1 store counters and bisect slots (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftColCounters` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColCountersFullC {
    pub segments: u64,
    pub wbuf_rows: u64,
    pub dirty_rows: u64,
    pub units: u64,
    pub units_pruned: u64,
    pub units_set: u64,
    pub rows_scanned: u64,
    pub point_units: u64,
    pub point_rows: u64,
    pub run_windows: u64,
    pub rows_vetted: u64,
    pub rows_log: u64,
    pub heap_pages: u64,
    pub bytes_decoded: u64,
    pub tests_made: u64,
    pub simd: c_int,
    pub pad_124: u32,
}

/// C-ABI mirror of `SiftCBisectSlots` header (4 bytes; flexible `slot[]` follows).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectSlotsC {
    pub mask: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftWbufSetStatsC {
    pub rows: i64,
    pub allocated: i64,
    pub consumed: i64,
    pub recbytes: i64,
    pub kept: i64,
    pub batches: i64,
}

/// C-ABI mirror of `DictLookHead` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DictLookHeadC {
    pub n: u32,
    pub fixed: u32,
    pub nbytes: u32,
    pub _pad0: u32,
    pub offs_at: u64,
    pub bytes_at: u64,
    pub boff_at: u64,
    pub blk_at: u64,
    pub blk_len: u64,
    pub perm_at: u64,
    pub perm_bits: u32,
    pub _pad1: u32,
    pub cum_at: u64,
    pub hash_at: u64,
    pub sig_at: u64,
    pub sig_lg: u32,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftStreamReader` (216 bytes; `npages` at offset 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStreamReaderC {
    pub _head: [u64; 15],
    pub npages: u32,
    pub _pad: u32,
    pub _tail: [u64; 11],
}

/// C-ABI mirror of `SiftCBisect` (first field is `spent: u64`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCBisectHeadC {
    pub spent: u64,
}
