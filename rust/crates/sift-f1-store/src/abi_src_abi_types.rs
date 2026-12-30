//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_F1_MAX_TEXT_TESTS: usize = 8;

/// C-ABI mirror of `SiftColIndexStats` (`src/col/api/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColIndexStatsC {
    pub nrows: u64,
    pub nsegments: u32,
    pub nwbuf: u32,
    pub wbuf_ovf: u32,
    pub wbuf_jnull: u32,
    pub wbuf_ovf_rows: u64,
    pub bytes: u64,
    pub nunits: u32,
    pub keyed_frac: f64,
    pub allvisible_frac: f64,
    pub clean_frac: f64,
    pub heap_pages: u32,
}

/// C-ABI mirror of PostgreSQL `ScanKeyData` (`access/skey.h`, 72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ScanKeyDataC {
    pub sk_flags: c_int,
    pub sk_attno: i16,
    pub sk_strategy: u16,
    pub sk_subtype: u32,
    pub sk_collation: u32,
    pub _sk_func: [u64; 6],
    pub sk_argument: usize,
}

/// C-ABI mirror of `SiftRing` (`src/core/ring.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRingC {
    pub count: u32,
}
