#![forbid(unsafe_code)]

//! Format 1 column format minors `3..55`, chunk/unit encoders (`COLU`/`COLK`),
//! and `DLTA` / `WBUFKEY` write-buffer wire codecs.
//!
//! Reuses `sift-codec` (`0xC5` cascade chunks, `0xC6` string lists) and
//! `sift-simd` (`popcount_slice`, `bits`) while preserving 100% bit-exact
//! Format 1 wire parity (`src/col/api/format.h`, `src/col/f1/{chunk.c,unit.c,enc/enc.h}`,
//! `src/table/f1/ffi.h`).

// ============================================================================
// Column format minors `3..55` (`src/col/api/format.h`)
// ============================================================================

pub(crate) const SIFT_COL_FORMAT_TAGS: u8 = 4;
pub const SIFT_COL_FORMAT_MINMAX: u8 = 7;
pub const SIFT_COL_FORMAT_CALENDAR: u8 = 8;
pub const SIFT_COL_FORMAT_ROWS: u8 = 9;
pub(crate) const SIFT_COL_FORMAT_SETS: u8 = 10;
pub(crate) const SIFT_COL_FORMAT_SUPER: u8 = 12;
pub(crate) const SIFT_COL_FORMAT_RUNS: u8 = 13;
pub(crate) const SIFT_COL_FORMAT_EXCEPT: u8 = 19;
pub(crate) const SIFT_COL_FORMAT_HLL: u8 = 20;
pub(crate) const SIFT_COL_FORMAT_KTAB: u8 = 22;
pub const SIFT_COL_FORMAT_MEASLEN: u8 = 36;

// ============================================================================
// Column chunk wire format (`SiftCChunk`, `SIFT_COLENC_*`, `SIFT_COLC_*`)
// ============================================================================

pub use crate::unit::*;
