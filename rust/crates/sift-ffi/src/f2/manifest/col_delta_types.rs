//! Live C-ABI FFI exports for Format 2 column deltas (`src/core/f2/col_delta/`),
//! replacing `src/core/f2/col_delta/coalesce.c` and `src/core/f2/col_delta/batch_enc.c`
//! and backed by `sift-f2-manifest::col_delta`.

pub(crate) use crate::f2::manifest::col_delta_core::sift_col_delta_decode_col;
pub(crate) use crate::f2::manifest::col_delta_core::sift_col_delta_encode;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_abi::agg::SIFT_CELL_F8;
pub(crate) use sift_abi::agg::SIFT_CELL_INT;
pub(crate) use sift_abi::agg::SIFT_CELL_STR;

use sift_abi::HostMemCtx;
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::col_delta::{
    SiftColDeltaEntryHdr, align8_usize, decode_varint_u32, decode_varint_u64, put_varint_u64,
    unzigzag_u64, varint_len_u64, zigzag_i64,
};

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_COL_DELTA_MAX_COLS_PER_REC;
pub(crate) const SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR: usize = 13;
pub(crate) const SIFT_COL_DELTA_MAX_PAYLOAD: usize = 3840;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_COL_DELTA_MAX_REC_BYTES;
pub(crate) const SIFT_COL_DELTA_MAX_ROW_ORDINAL: i64 = 8192;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDENT_FLAG_SUBXID;
pub(crate) const SIFT_CDENT_FLAG_NOOP: u8 = 1 << 1;
pub(crate) const SIFT_CDENT_FLAG_HAS_TIME0: u8 = 1 << 2;
pub(crate) const SIFT_CDENT_FLAG_HAS_TIME1: u8 = 1 << 3;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDENT_FLAG_LEAF_ADDR;
pub(crate) const SIFT_CDENT_FLAG_DIRTY_SCOPE: u8 = 1 << 6;
pub(crate) const SIFT_CDENT_FLAG_BATCH: u8 = 1 << 7;
pub(crate) const SIFT_CDENT_BATCH_FLAGS: u8 = SIFT_CDENT_FLAG_SUBXID
    | SIFT_CDENT_FLAG_HAS_TIME0
    | SIFT_CDENT_FLAG_HAS_TIME1
    | SIFT_CDENT_FLAG_LEAF_ADDR
    | SIFT_CDENT_FLAG_DIRTY_SCOPE;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDCOL_IS_NULL;
pub(crate) const SIFT_CDCOL_KIND_SHIFT: u8 = 1;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDCOL_GROUP_REPLACE;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDCOL_HAS_TAG;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDCOL_KIND_MASK;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_CDCOL_KEY_ABSENT;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CDPG_LEAVES;

pub(crate) const BATCH_FIXED_BYTES: usize = size_of::<SiftColDeltaEntryHdr>() + 4;
pub(crate) const STR_AGAIN: u64 = 1;
pub(crate) const STR_NULL: u64 = 3;

#[allow(unused_imports)]
pub use crate::abi::sift_types::CSiftCell;

impl Default for CSiftCell {
    fn default() -> Self {
        Self {
            isnull: false,
            tag: 0,
            i: 0,
            f: 0.0,
            s: ptr::null(),
            slen: 0,
            xp: ptr::null(),
            xplen: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaCol {
    pub attnum: i16,
    pub kind: u32,
    pub cell: CSiftCell,
    pub key_absent: bool,
    pub group_replace: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaTarget {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub tid: u64,
}

#[allow(unused_imports)]
pub use crate::abi::sift_types::CSiftColDeltaPatch;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaBatch {
    pub bytes: *mut u8,
    pub nbytes: u32,
    pub cap: u32,
    pub nentries: u16,
    pub page_flags: u16,
    pub dir_flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}

impl Default for CSiftColDeltaBatch {
    fn default() -> Self {
        // SAFETY: all-zero `SiftColDeltaBatch` is the standard C `{0}` initial state.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaRecs {
    pub p: *const u8,
    pub end: *const u8,
    pub rows: *const u8,
    pub rows_end: *const u8,
    pub bh: SiftColDeltaEntryHdr,
    pub left: u32,
    pub prev_ord: u32,
    pub prev_tid: u64,
    pub ncols: i32,
    pub attnum: [i16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub cflags: [u8; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_i: [i64; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_s: [*const u8; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_slen: [u16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub cols: [CSiftColDeltaCol; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub hdrs_only: bool,
    pub buf: [u8; SIFT_COL_DELTA_MAX_REC_BYTES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaMove {
    pub part_gen: u64,
    pub new_tid: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaRun {
    pub nrows: u32,
    pub nbytes: u32,
    pub prev_ord: u32,
    pub prev_tid: u64,
    pub first: SiftColDeltaEntryHdr,
    pub attnum: [i16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub cflags: [u8; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_i: [i64; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_soff: [i32; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_slen: [u16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub rows: [u8; SIFT_COL_DELTA_MAX_REC_BYTES],
    pub single: [u8; SIFT_COL_DELTA_MAX_REC_BYTES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStageColDelta {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub anchor_tid: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub subxid: u32,
    pub rec: *mut u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaStage {
    pub items: *mut CSiftStageColDelta,
    pub records: *mut HostMemCtx,
    pub n: i32,
    pub cap: i32,
    pub bytes: u64,
    pub sub_items: i32,
    pub part_bytes_tab: *mut c_void,
    pub part_bytes_cap: u32,
    pub part_bytes_n: u32,
    pub tids: *mut u64,
    pub tids_cap: u32,
    pub tids_n: u32,
    pub flushing: bool,
}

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
