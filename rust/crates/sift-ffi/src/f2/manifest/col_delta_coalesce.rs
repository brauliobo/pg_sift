//! Live C-ABI FFI stage coalescing exports replacing
//! `src/core/f2/col_delta/coalesce.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;

use crate::c_host::{sift_host_alloc, sift_host_free};

use super::col_delta_types::{
    CSiftCell, CSiftColDeltaCol, CSiftColDeltaPatch, CSiftColDeltaTarget, SIFT_CDCOL_IS_NULL,
    SIFT_CDCOL_KEY_ABSENT, SIFT_CDENT_FLAG_NOOP, SIFT_CDENT_FLAG_SUBXID, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_COL_DELTA_MAX_COLS_PER_REC, SIFT_COL_DELTA_MAX_REC_BYTES, col_kind,
    hdr_tid, sift_col_delta_decode_col, sift_col_delta_encode, sift_col_delta_stage_book,
};
pub use super::col_delta_types::{CSiftColDeltaStage, CSiftStageColDelta};

// ============================================================================
// 2. Stage Coalescing (replaces `src/core/f2/col_delta/coalesce.c`)
// ============================================================================

fn col_of_patch(p: &CSiftColDeltaPatch) -> CSiftColDeltaCol {
    let kind = col_kind(p.flags);
    let isnull = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
    let mut cell = CSiftCell {
        isnull,
        tag: p.tag,
        ..CSiftCell::default()
    };
    if !isnull {
        if kind == SIFT_CELL_INT {
            cell.i = p.val_bits as i64;
        } else if kind == SIFT_CELL_F8 {
            cell.f = f64::from_bits(p.val_bits);
        } else {
            cell.s = p.val_bits as usize as *const core::ffi::c_char;
            cell.slen = u32::from(p.vlen);
        }
    }
    CSiftColDeltaCol {
        attnum: p.attnum,
        kind,
        cell,
        key_absent: (p.flags & SIFT_CDCOL_KEY_ABSENT) != 0,
        group_replace: false,
    }
}

unsafe fn decode_record_columns(
    rec: *const u8,
    cols: &mut [CSiftColDeltaCol; SIFT_COL_DELTA_MAX_COLS_PER_REC],
) -> Option<usize> {
    // SAFETY: `rec` points to a valid column delta record.
    let h = unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) };
    // SAFETY: `p` and `end` bound the column payload of `rec`.
    let mut p = unsafe { rec.add(size_of::<SiftColDeltaEntryHdr>()) };
    // SAFETY: `end` is one past `h.rec_bytes`.
    let end = unsafe { rec.add(usize::from(h.rec_bytes)) };
    let mut n = 0usize;
    for _ in 0..usize::from(h.ncols) {
        let mut patch = CSiftColDeltaPatch::default();
        // SAFETY: `p..end` is inside the valid record; `sift_col_delta_decode_col` never throws.
        p = unsafe { sift_col_delta_decode_col(p, end, &mut patch) };
        if p.is_null() || n == SIFT_COL_DELTA_MAX_COLS_PER_REC {
            return None;
        }
        cols[n] = col_of_patch(&patch);
        n += 1;
    }
    Some(n)
}

/// Direct C-ABI export replacing `sift_col_delta_merge_records` (`src/core/f2/col_delta/coalesce.c`).
///
/// # Safety
/// `dst` must hold `cap` writable bytes; `first` and `second` must be valid records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_merge_records(
    dst: *mut u8,
    cap: u32,
    first: *const u8,
    second: *const u8,
) -> u32 {
    if dst.is_null() || first.is_null() || second.is_null() {
        return 0;
    }
    // SAFETY: `first` and `second` point to valid records.
    let a = unsafe { ptr::read_unaligned(first.cast::<SiftColDeltaEntryHdr>()) };
    // SAFETY: `second` points to a valid record.
    let b = unsafe { ptr::read_unaligned(second.cast::<SiftColDeltaEntryHdr>()) };
    let mut x = [CSiftColDeltaCol::default(); SIFT_COL_DELTA_MAX_COLS_PER_REC];
    let mut y = [CSiftColDeltaCol::default(); SIFT_COL_DELTA_MAX_COLS_PER_REC];
    // SAFETY: `first` and `second` are valid encoded records.
    let (Some(nx), Some(ny)) = (unsafe { decode_record_columns(first, &mut x) }, unsafe {
        decode_record_columns(second, &mut y)
    }) else {
        return 0;
    };
    let mut merged = [CSiftColDeltaCol::default(); SIFT_COL_DELTA_MAX_COLS_PER_REC];
    let mut n = 0usize;
    let (mut i, mut j) = (0usize, 0usize);
    while i < nx || j < ny {
        if n == SIFT_COL_DELTA_MAX_COLS_PER_REC {
            return 0;
        }
        if j == ny || (i < nx && x[i].attnum < y[j].attnum) {
            merged[n] = x[i];
            i += 1;
        } else {
            if i < nx && x[i].attnum == y[j].attnum {
                i += 1;
            }
            merged[n] = y[j];
            j += 1;
        }
        n += 1;
    }
    let target = CSiftColDeltaTarget {
        part_gen: a.part_gen,
        granule_id: a.granule_id,
        row_ordinal: a.row_ordinal,
        tid: hdr_tid(&a),
    };
    let flags = ((a.flags | b.flags) & !(SIFT_CDENT_FLAG_NOOP | SIFT_CDENT_FLAG_SUBXID))
        | if n == 0 { SIFT_CDENT_FLAG_NOOP } else { 0 }
        | (b.flags & SIFT_CDENT_FLAG_SUBXID);
    // SAFETY: `dst` holds `cap` writable bytes; `sift_col_delta_encode` never throws.
    unsafe {
        sift_col_delta_encode(
            dst,
            cap,
            &target,
            b.xmin,
            b.cid,
            flags,
            merged.as_ptr(),
            n as i32,
        )
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct StageOrder {
    part_id: u64,
    part_gen: u64,
    granule_id: u32,
    row_ordinal: u16,
    tid: u64,
    xmin: u32,
    at: usize,
}

/// Direct C-ABI export replacing `sift_col_delta_stage_coalesce` (`src/core/f2/col_delta/coalesce.c`).
///
/// # Safety
/// `st` must point to a valid mutable `SiftColDeltaStage`.
pub(crate) unsafe fn sift_col_delta_stage_coalesce(st: *mut CSiftColDeltaStage) -> i32 {
    // SAFETY: caller passes a valid mutable `CSiftColDeltaStage`.
    let Some(stage) = (unsafe { st.as_mut() }) else {
        return 0;
    };
    if stage.n < 2 || stage.items.is_null() {
        return 0;
    }
    let total = stage.n as usize;
    let mut ord: Vec<StageOrder> = Vec::with_capacity(total);
    for i in 0..total {
        // SAFETY: `i < stage.n` within `stage.items`.
        let it = unsafe { &*stage.items.add(i) };
        if !it.rec.is_null() {
            // SAFETY: `it.rec` points to a valid staged record.
            let h = unsafe { ptr::read_unaligned(it.rec.cast::<SiftColDeltaEntryHdr>()) };
            ord.push(StageOrder {
                part_id: it.part_id,
                part_gen: h.part_gen,
                granule_id: h.granule_id,
                row_ordinal: h.row_ordinal,
                tid: hdr_tid(&h),
                xmin: h.xmin,
                at: i,
            });
        }
    }
    ord.sort_unstable();
    let mut folded = 0i32;
    let mut rec_buf = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
    for k in 1..ord.len() {
        let prev = ord[k - 1];
        let cur = ord[k];
        if prev.part_id == cur.part_id
            && prev.part_gen == cur.part_gen
            && prev.granule_id == cur.granule_id
            && prev.row_ordinal == cur.row_ordinal
            && prev.tid == cur.tid
            && prev.xmin == cur.xmin
        {
            // SAFETY: `prev.at` and `cur.at` are distinct indices `< stage.n`.
            let (rec_i, rec_j, mg_j) = unsafe {
                let pi = &*stage.items.add(prev.at);
                let pj = &*stage.items.add(cur.at);
                (pi.rec, pj.rec, pj.manifest_gen)
            };
            // SAFETY: both records are valid and `rec_buf` is 4096 bytes.
            let n = unsafe {
                sift_col_delta_merge_records(
                    rec_buf.as_mut_ptr(),
                    SIFT_COL_DELTA_MAX_REC_BYTES as u32,
                    rec_i,
                    rec_j,
                )
            };
            if n == 0 {
                continue;
            }
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: allocates merged record in `stage.records` via `SIFT_HOST_TRY`.
            let copy = unsafe {
                sift_host_alloc(
                    stage.records,
                    ptr::null_mut(),
                    n as usize,
                    1,
                    false,
                    &mut eb,
                )
            }
            .cast::<u8>();
            if copy.is_null() {
                continue;
            }
            // SAFETY: `copy` is freshly allocated for `n` bytes; `rec_i` and `rec_j` are valid records.
            unsafe {
                ptr::copy_nonoverlapping(rec_buf.as_ptr(), copy, n as usize);
                let was = ptr::read_unaligned(rec_i.cast::<SiftColDeltaEntryHdr>());
                let gone = ptr::read_unaligned(rec_j.cast::<SiftColDeltaEntryHdr>());
                sift_col_delta_stage_book(
                    stage,
                    stage.items.add(prev.at),
                    i64::from(n) - i64::from(was.rec_bytes),
                    0,
                );
                sift_host_free(rec_i.cast::<c_void>());
                let pi = &mut *stage.items.add(prev.at);
                pi.rec = copy;
                if mg_j > pi.manifest_gen {
                    pi.manifest_gen = mg_j;
                }
                sift_col_delta_stage_book(
                    stage,
                    stage.items.add(cur.at),
                    -i64::from(gone.rec_bytes),
                    -1,
                );
                sift_host_free(rec_j.cast::<c_void>());
                (*stage.items.add(cur.at)).rec = ptr::null_mut();
            }
            ord[k].at = prev.at;
            ord[k].xmin = prev.xmin;
            folded += 1;
        }
    }
    let mut kept = 0usize;
    for i in 0..total {
        // SAFETY: `i < total` and `kept <= i` within `stage.items`.
        unsafe {
            let item = *stage.items.add(i);
            if !item.rec.is_null() {
                *stage.items.add(kept) = item;
                kept += 1;
            }
        }
    }
    stage.n = kept as i32;
    folded
}
