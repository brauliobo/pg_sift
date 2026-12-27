#![forbid(unsafe_code)]

//! Format 1 liveness runs (`live` v1 & `live2` v2 + `BND2` dirty-block bounds,
//! `dir_substrate`).
//!
//! Mirrors `src/core/f1/live/{live.h,live.c,repair.c}`:
//! - `Live1`: 8-byte `SiftLiveHeader` + dirty-SB bitmap + doc-rank liveness bits,
//!   atomic WAL clear, audit & repair, and P8 `dir_clear_order` (`SIFT_SEG_SCOPE` first).
//! - `Live2`: 48-byte `SiftLive2Header` + optional 14-field `dead_fdl` + dirty-SB bitmap,
//!   region offset table, `SiftLive2Region` rows, dead-posting table, and `BND2`
//!   dirty-block bound sidecar (`SIFT_LIVE2_BOUNDS_MAX = 2048`, FNV-1a checksum).

/// `BND2` dirty-block bound sidecar magic (`"BND2"`).
pub const SIFT_LIVE2_BOUNDS_MAGIC: u32 = 0x424E_4432;
/// Hard ceiling on persisted dirty-block bound override entries.
pub const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;

pub use crate::live2::live2_bounds_cap;
