//! C-ABI data shared by aggregate execution and `sift-ffi` (plan abi star).

use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;
use sift_pg_base::abi::consts::SIFT_STAR_MAX_KEYS;
use sift_pg_base::abi::consts::SIFT_STAR_MAX_PAY;

pub const SIFT_STAR_COLS: usize = SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_PAY;

/// C-ABI mirror of `SiftStarShape` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarShape {
    pub mode: u32,
    pub nkeys: c_int,
    pub null_safe: u32,
    pub date_to_ts_mask: u32,
    pub dim_date_to_ts_mask: u32,
    pub kcls: [u32; SIFT_STAR_MAX_KEYS],
    pub npay: c_int,
    pub pcls: [u32; SIFT_STAR_MAX_PAY],
    pub pwidth: [u8; SIFT_STAR_MAX_PAY],
    pub on: bool,
    pub lo_inc: bool,
    pub hi_inc: bool,
    pub sparse: bool,
    pub dense_span: u32,
    pub est_rows: u32,
    pub budget: u64,
}

/// C-ABI mirror of `SiftStarDim` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarDim {
    pub shape: CSiftStarShape,
    pub nrows: u32,
    pub cap: u32,
    pub bytes: u64,
    pub peak_bytes: u64,
    pub finished: bool,
    pub unique_keys: bool,
    pub col: [*mut u64; SIFT_STAR_COLS],
    pub len: [*mut u32; SIFT_STAR_COLS],
    pub null: [*mut u8; SIFT_STAR_COLS],
    pub arena: *mut c_char,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub lo: *mut i64,
    pub hi: *mut i64,
    pub period_ok: *mut u8,
    pub rng_ord: *mut u32,
    pub rng_lo: *mut i64,
    pub rng_hi: *mut i64,
    pub rng_max: *mut i64,
    pub nrng: u32,
    pub rng_size: u32,
    pub rng_disjoint: bool,
    pub hull_min: i64,
    pub hull_max: i64,
    pub ht_cap: u32,
    pub head: *mut u32,
    pub next: *mut u32,
    pub ndistinct: u32,
    pub nnull: u32,
    pub shared_matches: bool,
    pub matched: *mut u64,
    pub exact: *mut i64,
    pub nexact: u32,
    pub dense: bool,
    pub dbase: i64,
    pub dcap: u32,
    pub dhas: *mut u64,
    pub dpay: [*mut c_void; SIFT_STAR_MAX_PAY],
    pub dnull: [*mut u64; SIFT_STAR_MAX_PAY],
    pub dlen: [*mut u32; SIFT_STAR_MAX_PAY],
    pub lazy: *mut c_void,
}
