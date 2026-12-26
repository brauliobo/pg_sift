//! Live C-ABI FFI exports for Format 2 column deltas (`src/core/f2/col_delta/`),
//! replacing `src/core/f2/col_delta/coalesce.c` and `src/core/f2/col_delta/batch_enc.c`
//! and backed by `sift-f2-manifest::col_delta`.

pub(crate) use crate::f2::manifest::col_delta_core::{
    sift_col_delta_decode_col, sift_col_delta_encode,
};
use core::mem::size_of;
pub(crate) use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};

use sift_f2_manifest::col_delta::{
    SiftColDeltaEntryHdr, align8_usize, decode_varint_u32, decode_varint_u64, put_varint_u64,
    unzigzag_u64, varint_len_u64, zigzag_i64,
};

pub(crate) use crate::abi::consts::SIFT_COL_DELTA_MAX_COLS_PER_REC;
pub(crate) const SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR: usize = 13;
pub(crate) const SIFT_COL_DELTA_MAX_PAYLOAD: usize = 3840;
pub(crate) use crate::abi::consts::SIFT_COL_DELTA_MAX_REC_BYTES;
pub(crate) const SIFT_COL_DELTA_MAX_ROW_ORDINAL: i64 = 8192;

pub(crate) use crate::abi::consts::SIFT_CDENT_FLAG_SUBXID;
pub(crate) const SIFT_CDENT_FLAG_NOOP: u8 = 1 << 1;
pub(crate) const SIFT_CDENT_FLAG_HAS_TIME0: u8 = 1 << 2;
pub(crate) const SIFT_CDENT_FLAG_HAS_TIME1: u8 = 1 << 3;
pub(crate) use crate::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
pub(crate) const SIFT_CDENT_FLAG_DIRTY_SCOPE: u8 = 1 << 6;
pub(crate) const SIFT_CDENT_FLAG_BATCH: u8 = 1 << 7;
pub(crate) const SIFT_CDENT_BATCH_FLAGS: u8 = SIFT_CDENT_FLAG_SUBXID
    | SIFT_CDENT_FLAG_HAS_TIME0
    | SIFT_CDENT_FLAG_HAS_TIME1
    | SIFT_CDENT_FLAG_LEAF_ADDR
    | SIFT_CDENT_FLAG_DIRTY_SCOPE;

pub(crate) use crate::abi::consts::SIFT_CDCOL_IS_NULL;
pub(crate) use crate::abi::consts::{
    SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_KIND_MASK,
};
pub(crate) use crate::f2::consts::SIFT_CDCOL_KEY_ABSENT;
pub(crate) use sift_pg_table::types::SIFT_CDCOL_KIND_SHIFT;

pub(crate) use crate::abi::consts::SIFT_CDPG_LEAVES;

pub(crate) const BATCH_FIXED_BYTES: usize = size_of::<SiftColDeltaEntryHdr>() + 4;
pub(crate) const STR_AGAIN: u64 = 1;
pub(crate) const STR_NULL: u64 = 3;

pub use crate::abi::sift_types::CSiftCell;

pub use sift_pg_table::types::CSiftColDeltaCol;

pub use sift_pg_table::types::CSiftColDeltaTarget;

pub use crate::abi::sift_types::CSiftColDeltaPatch;

pub use sift_pg_table::types::CSiftColDeltaBatch;

pub use sift_pg_table::types::CSiftColDeltaRecs;

pub use sift_pg_table::types::CSiftColDeltaMove;

pub use sift_pg_table::types::CSiftColDeltaRun;

pub use sift_pg_table::types::CSiftStageColDelta;

pub use sift_pg_table::types::CSiftColDeltaStage;

pub(crate) use crate::f2::manifest::fm_entry::sift_col_delta_stage_book;

#[inline]
pub(crate) const fn col_kind(flags: u8) -> u32 {
    ((flags & SIFT_CDCOL_KIND_MASK) >> SIFT_CDCOL_KIND_SHIFT) as u32
}

#[inline]
pub(crate) const fn pack_col_flags(isnull: bool, kind: u32) -> u8 {
    (if isnull { SIFT_CDCOL_IS_NULL } else { 0 }) | (((kind & 3) as u8) << SIFT_CDCOL_KIND_SHIFT)
}

#[inline]
pub(crate) const fn hdr_tid(h: &SiftColDeltaEntryHdr) -> u64 {
    ((h.tid_blk as u64) << 16) | (h.tid_off as u64)
}

#[inline]
pub(crate) const fn zigzag(v: i64) -> u64 {
    zigzag_i64(v)
}

#[inline]
pub(crate) const fn unzigzag(v: u64) -> i64 {
    unzigzag_u64(v)
}

#[inline]
pub(crate) const fn varint_len(v: u64) -> u32 {
    varint_len_u64(v)
}

#[inline]
pub(crate) fn put_varint(v: u64, dst: &mut [u8], pos: &mut usize) {
    put_varint_u64(v, dst, pos);
}

#[inline]
pub(crate) unsafe fn get_varint64_n(p: *const u8, end: *const u8) -> Option<(*const u8, u64)> {
    if p >= end {
        return None;
    }
    // SAFETY: caller guarantees `[p, end)` is a valid readable slice inside the record buffer.
    let slice = unsafe { core::slice::from_raw_parts(p, end.offset_from(p) as usize) };
    let (n, val) = decode_varint_u64(slice)?;
    // SAFETY: `n <= slice.len()`, so `p.add(n) <= end`.
    Some((unsafe { p.add(n) }, val))
}

#[inline]
pub(crate) unsafe fn get_varint32_n(p: *const u8, end: *const u8) -> Option<(*const u8, u64)> {
    if p >= end {
        return None;
    }
    // SAFETY: caller guarantees `[p, end)` is a valid readable slice inside the record buffer.
    let slice = unsafe { core::slice::from_raw_parts(p, end.offset_from(p) as usize) };
    let (n, val) = decode_varint_u32(slice)?;
    // SAFETY: `n <= slice.len()`, so `p.add(n) <= end`.
    Some((unsafe { p.add(n) }, val))
}

#[inline]
pub(crate) const fn align8(n: usize) -> usize {
    align8_usize(n)
}

#[inline]
pub(crate) const fn batch_cflags(cflags: u8) -> u8 {
    if col_kind(cflags) == SIFT_CELL_STR {
        cflags & !SIFT_CDCOL_IS_NULL
    } else {
        cflags
    }
}
