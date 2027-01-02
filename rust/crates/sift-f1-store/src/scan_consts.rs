//! Pure-Rust Format 1 scan ABI constants (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const COLO_TABLE: u32 = 0x8000;
pub const SIFT_COLO_NOWBUF: u32 = 1;
pub const SIFT_COLO_NOCHECKS: u32 = 2;
pub const SIFT_COLO_SNAP_HELD: u32 = 4;
pub const SIFT_COLO_POINT_TIDS: u32 = 32;
pub const SIFT_COLO_POINT_LAZY: u32 = 128;
pub const SIFT_COLO_SCOPE: u32 = 256;
pub const INL_ID_FLAG: u64 = 1u64 << 62;
pub const COL_TEST_CACHE: usize = 16;
pub const SIFT_GORD_PIN_MAX: usize = 16;
pub const SIFT_CPOINT_MAX_KEYS: c_int = 65536;
pub const SIFT_CPOINT_MIN_KEYS: c_int = 64;
pub const SIFT_CPOINT_MAX_RANGE: u64 = 64;
pub const SIFT_CPOINT_UNIT_KEYS: u64 = 16;
pub const SIFT_CPOINT_CHUNK_MIN: u32 = 65;
pub const SIFT_CORDER_MAX_ROWS: u32 = 16384;
pub const SIFT_CORDER_MAX_KEYS: u32 = 512;
pub const SIFT_CWBUF_LOOKUP_MAX: c_int = 65536;
pub const COL_MARK_ROW_PRICE: f64 = 320.0;
pub const COL_DV_UNIT_PRICE: f64 = 2000.0;
pub const COL_DV_ROW_PRICE: f64 = 80.0;
