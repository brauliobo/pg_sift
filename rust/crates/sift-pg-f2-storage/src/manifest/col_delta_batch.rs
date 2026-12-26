//! Live C-ABI FFI batch encoding and decoding exports replacing
//! `src/core/f2/col_delta/batch_enc.c`.

use core::ffi::c_char;
use core::mem::size_of;
use core::{ptr, slice};

use sift_f2_manifest::col_delta::{
    SIFT_CD_ATT_TID_REMAP, SiftColDeltaColHdr, SiftColDeltaEntryHdr, cd_att_bit, cd_tid_bit,
};

use super::col_delta_types::{
    BATCH_FIXED_BYTES, CSiftCell, CSiftColDeltaCol, CSiftColDeltaTarget, SIFT_CDCOL_GROUP_REPLACE,
    SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KEY_ABSENT, SIFT_CDENT_BATCH_FLAGS,
    SIFT_CDENT_FLAG_BATCH, SIFT_CDENT_FLAG_LEAF_ADDR, SIFT_CDPG_LEAVES, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR,
    SIFT_COL_DELTA_MAX_COLS_PER_REC, SIFT_COL_DELTA_MAX_PAYLOAD, SIFT_COL_DELTA_MAX_REC_BYTES,
    SIFT_COL_DELTA_MAX_ROW_ORDINAL, STR_AGAIN, STR_NULL, align8, batch_cflags, col_kind,
    get_varint32_n, get_varint64_n, hdr_tid, pack_col_flags, put_varint, sift_col_delta_decode_col,
    sift_col_delta_encode, unzigzag, varint_len, zigzag,
};
pub use super::col_delta_types::{
    CSiftColDeltaBatch, CSiftColDeltaMove, CSiftColDeltaPatch, CSiftColDeltaRecs, CSiftColDeltaRun,
};

// ============================================================================
// 1. Batch Encoding & Decoding (replaces `src/core/f2/col_delta/batch_enc.c`)
// ============================================================================

/// # Safety
/// `rec` must point to at least `sizeof(SiftColDeltaEntryHdr) + 2` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_rec_rows(rec: *const u8) -> u32 {
    if rec.is_null() {
        return 0;
    }
    // SAFETY: caller passes a valid encoded column delta record.
    let h = unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) };
    if (h.flags & SIFT_CDENT_FLAG_BATCH) != 0 {
        // SAFETY: batch records carry `uint16 nrows` immediately after `SiftColDeltaEntryHdr`.
        let n = unsafe {
            ptr::read_unaligned(rec.add(size_of::<SiftColDeltaEntryHdr>()).cast::<u16>())
        };
        u32::from(n)
    } else {
        1
    }
}

/// # Safety
/// `it` must be writable; `[p, end)` must be a valid range of whole records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_recs_init(
    it: *mut CSiftColDeltaRecs,
    p: *const u8,
    end: *const u8,
) {
    // SAFETY: caller passes a valid writable `CSiftColDeltaRecs`.
    if let Some(iter) = unsafe { it.as_mut() } {
        iter.p = p;
        iter.end = end;
        iter.rows = ptr::null();
        iter.left = 0;
        iter.hdrs_only = false;
    }
}

/// # Safety
/// `it` must be writable; `[p, end)` must be a valid range of whole records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_recs_init_hdrs(
    it: *mut CSiftColDeltaRecs,
    p: *const u8,
    end: *const u8,
) {
    // SAFETY: delegates to `sift_col_delta_recs_init` with the same valid pointers.
    unsafe { sift_col_delta_recs_init(it, p, end) };
    // SAFETY: caller passes a valid writable `CSiftColDeltaRecs`.
    if let Some(iter) = unsafe { it.as_mut() } {
        iter.hdrs_only = true;
    }
}

/// # Safety
/// `it` must point to an initialized iterator positioned at a batch row; `out` writable.
pub(crate) unsafe fn sift_col_delta_recs_patch(
    it: *const CSiftColDeltaRecs,
    k: i32,
    out: *mut CSiftColDeltaPatch,
) {
    // SAFETY: caller passes valid `it` and `out`.
    let (Some(iter), Some(dst)) = (unsafe { it.as_ref() }, unsafe { out.as_mut() }) else {
        return;
    };
    let idx = k as usize;
    if idx >= SIFT_COL_DELTA_MAX_COLS_PER_REC {
        return;
    }
    let col = &iter.cols[idx];
    *dst = CSiftColDeltaPatch {
        row_ordinal: iter.prev_ord as u16,
        attnum: col.attnum,
        flags: pack_col_flags(col.cell.isnull, col.kind),
        tag: 0,
        vlen: 0,
        val_bits: 0,
    };
    if col.cell.isnull {
        return;
    }
    if col.kind == SIFT_CELL_F8 {
        dst.val_bits = col.cell.f.to_bits();
    } else if col.kind == SIFT_CELL_STR {
        dst.val_bits = col.cell.s as usize as u64;
        dst.vlen = col.cell.slen as u16;
    } else {
        dst.val_bits = col.cell.i as u64;
    }
}

/// # Safety
/// `h` and `out` must be valid; either `it` (when `rec` is null) or `rec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_decode_move(
    it: *const CSiftColDeltaRecs,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
    out: *mut CSiftColDeltaMove,
) -> bool {
    // SAFETY: caller passes valid `h` and `out`.
    let (Some(hdr), Some(dst)) = (unsafe { h.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    if (hdr.flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0 || hdr.ncols == 0 {
        return false;
    }
    let mut col = CSiftColDeltaPatch::default();
    if rec.is_null() {
        if it.is_null() {
            return false;
        }
        // SAFETY: `it` is non-null and holds the decoded batch row.
        unsafe { sift_col_delta_recs_patch(it, 0, &mut col) };
    } else {
        // SAFETY: `rec` holds at least `hdr.rec_bytes` readable bytes.
        let next = unsafe {
            sift_col_delta_decode_col(
                rec.add(size_of::<SiftColDeltaEntryHdr>()),
                rec.add(usize::from(hdr.rec_bytes)),
                &mut col,
            )
        };
        if next.is_null() {
            return false;
        }
    }
    if col.attnum != SIFT_CD_ATT_TID_REMAP {
        return false;
    }
    dst.part_gen = hdr.part_gen;
    dst.new_tid = col.val_bits;
    dst.granule_id = hdr.granule_id;
    dst.row_ordinal = hdr.row_ordinal;
    true
}

unsafe fn recs_open_batch(
    iter: &mut CSiftColDeltaRecs,
    rec: *const u8,
    h: &SiftColDeltaEntryHdr,
) -> *const u8 {
    // SAFETY: `rec` is a verified batch record of `h.rec_bytes` bytes.
    unsafe {
        let mut p = rec.add(BATCH_FIXED_BYTES);
        iter.bh = *h;
        iter.left = u32::from(ptr::read_unaligned(
            rec.add(size_of::<SiftColDeltaEntryHdr>()).cast::<u16>(),
        ));
        iter.ncols = i32::from(h.ncols);
        iter.prev_ord = u32::from(h.row_ordinal);
        iter.prev_tid = hdr_tid(h);
        for k in 0..usize::from(h.ncols) {
            let ch = ptr::read_unaligned(p.cast::<SiftColDeltaColHdr>());
            p = p.add(size_of::<SiftColDeltaColHdr>());
            iter.attnum[k] = ch.attnum;
            iter.cflags[k] = ch.flags;
            iter.prev_i[k] = 0;
            iter.prev_s[k] = ptr::null();
            iter.prev_slen[k] = 0;
        }
        iter.rows_end = rec.add(usize::from(h.rec_bytes));
        p
    }
}

unsafe fn recs_row(
    iter: &mut CSiftColDeltaRecs,
    rec_out: &mut *const u8,
    h_out: &mut SiftColDeltaEntryHdr,
) -> bool {
    let mut p = iter.rows;
    let end = iter.rows_end;
    // SAFETY: batch records are pre-verified before iteration; bounds checked via `Option`.
    let Some((p1, dx_ord)) = (unsafe { get_varint64_n(p, end) }) else {
        return false;
    };
    iter.prev_ord = (i64::from(iter.prev_ord).wrapping_add(unzigzag(dx_ord))) as u32;
    // SAFETY: `p1 <= end`.
    let Some((mut p2, dx_tid)) = (unsafe { get_varint64_n(p1, end) }) else {
        return false;
    };
    iter.prev_tid = (iter.prev_tid as i64).wrapping_add(unzigzag(dx_tid)) as u64;
    let ncols = iter.ncols as usize;
    for k in 0..ncols {
        let kind = col_kind(iter.cflags[k]);
        iter.cols[k] = CSiftColDeltaCol {
            attnum: iter.attnum[k],
            kind,
            cell: CSiftCell::default(),
            key_absent: false,
            group_replace: false,
        };
        if (iter.cflags[k] & SIFT_CDCOL_IS_NULL) != 0 {
            iter.cols[k].cell.isnull = true;
        } else if kind == SIFT_CELL_F8 {
            // SAFETY: check remaining bytes before reading unaligned f64.
            if (end as usize).saturating_sub(p2 as usize) < size_of::<f64>() {
                return false;
            }
            // SAFETY: verified >= 8 bytes remain in `[p2, end)`.
            let bits = unsafe { ptr::read_unaligned(p2.cast::<u64>()) };
            iter.cols[k].cell.f = f64::from_bits(bits);
            // SAFETY: advancing by 8 stays `<= end`.
            p2 = unsafe { p2.add(size_of::<f64>()) };
        } else if kind == SIFT_CELL_STR {
            // SAFETY: `p2 <= end`.
            let Some((next, x)) = (unsafe { get_varint32_n(p2, end) }) else {
                return false;
            };
            p2 = next;
            if x == STR_NULL {
                iter.cols[k].cell.isnull = true;
                continue;
            }
            if x != STR_AGAIN {
                let slen = (x >> 1) as usize;
                if (end as usize).saturating_sub(p2 as usize) < slen {
                    return false;
                }
                iter.prev_slen[k] = slen as u16;
                iter.prev_s[k] = p2;
                // SAFETY: verified `slen` bytes remain in `[p2, end)`.
                p2 = unsafe { p2.add(slen) };
            }
            iter.cols[k].cell.s = iter.prev_s[k].cast();
            iter.cols[k].cell.slen = u32::from(iter.prev_slen[k]);
        } else {
            // SAFETY: `p2 <= end`.
            let Some((next, x)) = (unsafe { get_varint64_n(p2, end) }) else {
                return false;
            };
            p2 = next;
            iter.prev_i[k] = iter.prev_i[k].wrapping_add(unzigzag(x));
            iter.cols[k].cell.i = iter.prev_i[k];
        }
    }
    p = p2;
    iter.rows = p;
    iter.left -= 1;
    if iter.hdrs_only {
        *h_out = iter.bh;
        h_out.flags &= !SIFT_CDENT_FLAG_BATCH;
        h_out.row_ordinal = iter.prev_ord as u16;
        h_out.tid_blk = (iter.prev_tid >> 16) as u32;
        h_out.tid_off = (iter.prev_tid & 0xFFFF) as u16;
        *rec_out = ptr::null();
        return true;
    }
    let target = CSiftColDeltaTarget {
        part_gen: iter.bh.part_gen,
        granule_id: iter.bh.granule_id,
        row_ordinal: iter.prev_ord as u16,
        tid: iter.prev_tid,
    };
    // SAFETY: `iter.buf` is 4096 bytes and `iter.cols` holds `iter.ncols` entries;
    // `sift_col_delta_encode` never throws.
    let n = unsafe {
        sift_col_delta_encode(
            iter.buf.as_mut_ptr(),
            SIFT_COL_DELTA_MAX_REC_BYTES as u32,
            &target,
            iter.bh.xmin,
            iter.bh.cid,
            iter.bh.flags & !SIFT_CDENT_FLAG_BATCH,
            iter.cols.as_ptr(),
            iter.ncols,
        )
    };
    if n == 0 {
        return false;
    }
    // SAFETY: `iter.buf` starts with the newly encoded `SiftColDeltaEntryHdr`.
    *h_out = unsafe { ptr::read_unaligned(iter.buf.as_ptr().cast::<SiftColDeltaEntryHdr>()) };
    *rec_out = iter.buf.as_ptr();
    true
}

/// # Safety
/// `it`, `rec`, and `h` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_recs_next(
    it: *mut CSiftColDeltaRecs,
    rec: *mut *const u8,
    h: *mut SiftColDeltaEntryHdr,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(iter), Some(rec_out), Some(h_out)) =
        (unsafe { it.as_mut() }, unsafe { rec.as_mut() }, unsafe {
            h.as_mut()
        })
    else {
        return false;
    };
    if iter.left == 0 {
        if iter.p >= iter.end {
            return false;
        }
        // SAFETY: `iter.p` points to a whole validated record inside `[p, end)`.
        *h_out = unsafe { ptr::read_unaligned(iter.p.cast::<SiftColDeltaEntryHdr>()) };
        if (h_out.flags & SIFT_CDENT_FLAG_BATCH) == 0 {
            *rec_out = iter.p;
            // SAFETY: advancing by `rec_bytes` stays within `<= iter.end`.
            iter.p = unsafe { iter.p.add(usize::from(h_out.rec_bytes)) };
            return true;
        }
        // SAFETY: `iter.p` is a valid batch record.
        iter.rows = unsafe { recs_open_batch(iter, iter.p, h_out) };
        // SAFETY: advancing by `rec_bytes` stays within `<= iter.end`.
        iter.p = unsafe { iter.p.add(usize::from(h_out.rec_bytes)) };
    }
    // SAFETY: `iter.rows` points to the next encoded row within `iter.rows_end`.
    unsafe { recs_row(iter, rec_out, h_out) }
}

const ERR_BATCH_FLAGS: &[u8] = b"a batch has flags or a column count the format does not allow\0";
const ERR_BATCH_TOO_SHORT: &[u8] = b"a batch is shorter than its header and its columns\0";
const ERR_FEW_ROWS: &[u8] = b"a batch has fewer rows than the format makes a batch of\0";
const ERR_BAD_COL: &[u8] = b"a column of a batch is not one of the format\0";
const ERR_BATCH_ROW: &[u8] = b"the row of a batch is not one of the format\0";
const ERR_BAD_ROW_ADDR: &[u8] = b"a batch names a row the format does not have\0";
const ERR_TRAILING: &[u8] = b"a batch has bytes past its rows\0";
const ERR_PAD: &[u8] = b"the padding of a batch is not zero\0";

#[inline]
const fn cstr_ptr(s: &'static [u8]) -> *const c_char {
    s.as_ptr().cast::<c_char>()
}

/// # Safety
/// `rec` must be valid for `avail` readable bytes; `summary` is optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_batch_check(
    rec: *const u8,
    avail: u32,
    summary: *mut CSiftColDeltaBatch,
) -> *const c_char {
    if rec.is_null() || (avail as usize) < size_of::<SiftColDeltaEntryHdr>() {
        return cstr_ptr(ERR_BATCH_TOO_SHORT);
    }
    // SAFETY: `avail >= sizeof(SiftColDeltaEntryHdr)`.
    let h = unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) };
    let leaf_addr = (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0;
    let max_cols = if leaf_addr {
        SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR
    } else {
        SIFT_COL_DELTA_MAX_COLS_PER_REC
    };
    if (h.flags & !(SIFT_CDENT_FLAG_BATCH | SIFT_CDENT_BATCH_FLAGS)) != 0
        || h.ncols == 0
        || usize::from(h.ncols) > max_cols
    {
        return cstr_ptr(ERR_BATCH_FLAGS);
    }
    let rec_bytes = usize::from(h.rec_bytes);
    if (avail as usize) < rec_bytes
        || rec_bytes < BATCH_FIXED_BYTES + usize::from(h.ncols) * size_of::<SiftColDeltaColHdr>()
    {
        return cstr_ptr(ERR_BATCH_TOO_SHORT);
    }
    // SAFETY: `rec_bytes >= BATCH_FIXED_BYTES`.
    let nrows = unsafe {
        u32::from(ptr::read_unaligned(
            rec.add(size_of::<SiftColDeltaEntryHdr>()).cast::<u16>(),
        ))
    };
    if nrows < 2 {
        return cstr_ptr(ERR_FEW_ROWS);
    }
    // SAFETY: `rec` has at least `rec_bytes` readable bytes.
    let mut p = unsafe { rec.add(BATCH_FIXED_BYTES) };
    // SAFETY: `end` is one past `rec_bytes`.
    let end = unsafe { rec.add(rec_bytes) };
    let mut prev: i16 = -1;
    let mut remap: i32 = -1;
    let mut col_hdrs = [SiftColDeltaColHdr::default(); SIFT_COL_DELTA_MAX_COLS_PER_REC];
    // SAFETY: `summary` is optional; valid when non-null.
    let mut sum_ref = unsafe { summary.as_mut() };

    for (k, ch_slot) in col_hdrs.iter_mut().take(usize::from(h.ncols)).enumerate() {
        // SAFETY: header bounds already checked above.
        let ch = unsafe { ptr::read_unaligned(p.cast::<SiftColDeltaColHdr>()) };
        // SAFETY: advancing by 4 stays within `end`.
        p = unsafe { p.add(size_of::<SiftColDeltaColHdr>()) };
        let kind = col_kind(ch.flags);
        let isnull = (ch.flags & SIFT_CDCOL_IS_NULL) != 0;
        if ch.attnum <= prev
            || ch.pad != 0
            || ch.flags != pack_col_flags(isnull, kind)
            || (kind != SIFT_CELL_INT && kind != SIFT_CELL_F8 && kind != SIFT_CELL_STR)
            || (ch.attnum == SIFT_CD_ATT_TID_REMAP
                && (!leaf_addr || kind != SIFT_CELL_INT || isnull))
        {
            return cstr_ptr(ERR_BAD_COL);
        }
        if let Some(s) = sum_ref.as_deref_mut() {
            s.attnum_bloom |= cd_att_bit(ch.attnum);
            if ch.attnum == SIFT_CD_ATT_TID_REMAP {
                remap = k as i32;
            } else {
                s.page_flags |= SIFT_CDPG_LEAVES;
            }
        }
        prev = ch.attnum;
        *ch_slot = ch;
    }

    let mut ord = i64::from(h.row_ordinal);
    let mut tid = hdr_tid(&h) as i64;
    let mut tid_bloom = 0u64;
    let mut remapped_tid = 0u64;
    let mut seen_str = [false; SIFT_COL_DELTA_MAX_COLS_PER_REC];

    for r in 0..nrows {
        // SAFETY: `p <= end`.
        let Some((p1, x_ord)) = (unsafe { get_varint64_n(p, end) }) else {
            return cstr_ptr(ERR_BATCH_ROW);
        };
        if (r == 0 && x_ord != 0) || x_ord >= 2 * (SIFT_COL_DELTA_MAX_ROW_ORDINAL as u64) {
            return cstr_ptr(ERR_BATCH_ROW);
        }
        ord += unzigzag(x_ord);
        // SAFETY: `p1 <= end`.
        let Some((mut p2, x_tid)) = (unsafe { get_varint64_n(p1, end) }) else {
            return cstr_ptr(ERR_BATCH_ROW);
        };
        if (r == 0 && x_tid != 0) || x_tid >= (1u64 << 49) {
            return cstr_ptr(ERR_BATCH_ROW);
        }
        tid += unzigzag(x_tid);
        if !(0..SIFT_COL_DELTA_MAX_ROW_ORDINAL).contains(&ord)
            || !(0..(1i64 << 48)).contains(&tid)
            || (tid & 0xFFFF) == 0
        {
            return cstr_ptr(ERR_BAD_ROW_ADDR);
        }
        if sum_ref.is_some() {
            tid_bloom |= cd_tid_bit(tid as u64);
        }
        for (k, ch) in col_hdrs.iter().take(usize::from(h.ncols)).enumerate() {
            if (ch.flags & SIFT_CDCOL_IS_NULL) != 0 {
                continue;
            }
            let kind = col_kind(ch.flags);
            if kind == SIFT_CELL_F8 {
                if (end as usize).saturating_sub(p2 as usize) < size_of::<f64>() {
                    return cstr_ptr(ERR_BATCH_ROW);
                }
                // SAFETY: verified >= 8 bytes remain.
                p2 = unsafe { p2.add(size_of::<f64>()) };
            } else if kind == SIFT_CELL_STR {
                // SAFETY: `p2 <= end`.
                let Some((next, x)) = (unsafe { get_varint32_n(p2, end) }) else {
                    return cstr_ptr(ERR_BATCH_ROW);
                };
                p2 = next;
                if x == STR_AGAIN {
                    if !seen_str[k] {
                        return cstr_ptr(ERR_BATCH_ROW);
                    }
                } else if x == STR_NULL {
                    continue;
                } else {
                    let slen = (x >> 1) as usize;
                    if (x & 1) != 0
                        || slen > SIFT_COL_DELTA_MAX_PAYLOAD
                        || (end as usize).saturating_sub(p2 as usize) < slen
                    {
                        return cstr_ptr(ERR_BATCH_ROW);
                    }
                    // SAFETY: verified `slen` bytes remain.
                    p2 = unsafe { p2.add(slen) };
                }
                seen_str[k] = true;
            } else {
                // SAFETY: `p2 <= end`.
                let Some((next, x)) = (unsafe { get_varint64_n(p2, end) }) else {
                    return cstr_ptr(ERR_BATCH_ROW);
                };
                p2 = next;
                if k as i32 == remap {
                    remapped_tid = remapped_tid.wrapping_add(unzigzag(x) as u64);
                    tid_bloom |= cd_tid_bit(remapped_tid);
                }
            }
        }
        p = p2;
    }

    let rem = (end as usize).saturating_sub(p as usize);
    if rem >= 8 {
        return cstr_ptr(ERR_TRAILING);
    }
    for i in 0..rem {
        // SAFETY: `i < rem` stays within `[p, end)`.
        if unsafe { *p.add(i) } != 0 {
            return cstr_ptr(ERR_PAD);
        }
    }
    if let Some(s) = sum_ref {
        s.tid_bloom |= tid_bloom;
    }
    ptr::null()
}

/// # Safety
/// `r` must point to a writable `CSiftColDeltaRun`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_run_init(r: *mut CSiftColDeltaRun) {
    // SAFETY: caller passes a valid writable `CSiftColDeltaRun`.
    if let Some(run) = unsafe { r.as_mut() } {
        run.nrows = 0;
        run.nbytes = 0;
    }
}

struct DecodedRow {
    h: SiftColDeltaEntryHdr,
    attnum: [i16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    cflags: [u8; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    v: [i64; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    s: [*const u8; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    slen: [u16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
}

unsafe fn row_of(rec: *const u8) -> (SiftColDeltaEntryHdr, Option<DecodedRow>) {
    // SAFETY: `rec` points to a validated single-row record.
    let h = unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) };
    if (h.flags & !SIFT_CDENT_BATCH_FLAGS) != 0 || h.ncols == 0 {
        return (h, None);
    }
    let mut row = DecodedRow {
        h,
        attnum: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
        cflags: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
        v: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
        s: [ptr::null(); SIFT_COL_DELTA_MAX_COLS_PER_REC],
        slen: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    };
    // SAFETY: `rec` holds `h.rec_bytes` readable bytes.
    let mut p = unsafe { rec.add(size_of::<SiftColDeltaEntryHdr>()) };
    // SAFETY: `end` is one past `h.rec_bytes`.
    let end = unsafe { rec.add(usize::from(h.rec_bytes)) };
    for k in 0..usize::from(h.ncols) {
        let mut col = CSiftColDeltaPatch::default();
        // SAFETY: `p..end` is inside the valid record; `sift_col_delta_decode_col` never throws.
        p = unsafe { sift_col_delta_decode_col(p, end, &mut col) };
        if p.is_null()
            || (col.flags & (SIFT_CDCOL_HAS_TAG | SIFT_CDCOL_KEY_ABSENT | SIFT_CDCOL_GROUP_REPLACE))
                != 0
        {
            return (h, None);
        }
        row.attnum[k] = col.attnum;
        row.cflags[k] = col.flags;
        if (col.flags & SIFT_CDCOL_IS_NULL) != 0 {
            continue;
        }
        if col_kind(col.flags) == SIFT_CELL_STR {
            row.s[k] = col.val_bits as usize as *const u8;
            row.slen[k] = col.vlen;
        } else {
            row.v[k] = col.val_bits as i64;
        }
    }
    (h, Some(row))
}

fn run_alike(r: &CSiftColDeltaRun, row: &DecodedRow) -> bool {
    let f = &r.first;
    if f.part_gen != row.h.part_gen
        || f.granule_id != row.h.granule_id
        || f.xmin != row.h.xmin
        || f.cid != row.h.cid
        || f.flags != row.h.flags
        || f.ncols != row.h.ncols
    {
        return false;
    }
    for k in 0..usize::from(f.ncols) {
        if r.attnum[k] != row.attnum[k] || r.cflags[k] != batch_cflags(row.cflags[k]) {
            return false;
        }
    }
    true
}

fn str_again(r: &CSiftColDeltaRun, row: &DecodedRow, k: usize) -> bool {
    if r.prev_soff[k] < 0 || r.prev_slen[k] != row.slen[k] {
        return false;
    }
    let off = r.prev_soff[k] as usize;
    let len = usize::from(row.slen[k]);
    if len == 0 {
        return true;
    }
    // SAFETY: `row.s[k]` points to `len` readable bytes from the input record.
    let rhs = unsafe { slice::from_raw_parts(row.s[k], len) };
    &r.rows[off..off + len] == rhs
}

fn batch_bytes(r: &CSiftColDeltaRun, extra: usize) -> usize {
    align8(
        BATCH_FIXED_BYTES
            + usize::from(r.first.ncols) * size_of::<SiftColDeltaColHdr>()
            + (r.nbytes as usize)
            + extra,
    )
}

fn row_bytes(r: &CSiftColDeltaRun, row: &DecodedRow) -> usize {
    let mut n = varint_len(zigzag(
        i64::from(row.h.row_ordinal).wrapping_sub(i64::from(r.prev_ord)),
    )) as usize
        + varint_len(zigzag(
            (hdr_tid(&row.h) as i64).wrapping_sub(r.prev_tid as i64),
        )) as usize;
    for k in 0..usize::from(row.h.ncols) {
        let kind = col_kind(row.cflags[k]);
        let isnull = (row.cflags[k] & SIFT_CDCOL_IS_NULL) != 0;
        if kind == SIFT_CELL_STR {
            n += if isnull || str_again(r, row, k) {
                1
            } else {
                varint_len(u64::from(row.slen[k]) << 1) as usize + usize::from(row.slen[k])
            };
        } else if isnull {
            continue;
        } else if kind == SIFT_CELL_F8 {
            n += size_of::<f64>();
        } else {
            n += varint_len(zigzag(row.v[k].wrapping_sub(r.prev_i[k]))) as usize;
        }
    }
    n
}

fn run_put(r: &mut CSiftColDeltaRun, rec: *const u8, row: &DecodedRow) {
    if r.nrows == 0 {
        r.nbytes = 0;
        r.first = row.h;
        // SAFETY: `rec` holds `row.h.rec_bytes <= 4096` readable bytes.
        unsafe {
            ptr::copy_nonoverlapping(rec, r.single.as_mut_ptr(), usize::from(row.h.rec_bytes));
        }
        r.attnum = row.attnum;
        for k in 0..usize::from(row.h.ncols) {
            r.cflags[k] = batch_cflags(row.cflags[k]);
        }
        r.prev_i = [0; SIFT_COL_DELTA_MAX_COLS_PER_REC];
        r.prev_soff = [-1; SIFT_COL_DELTA_MAX_COLS_PER_REC];
        r.prev_slen = [0; SIFT_COL_DELTA_MAX_COLS_PER_REC];
        r.prev_ord = u32::from(row.h.row_ordinal);
        r.prev_tid = hdr_tid(&row.h);
    }
    let mut pos = r.nbytes as usize;
    put_varint(
        zigzag(i64::from(row.h.row_ordinal).wrapping_sub(i64::from(r.prev_ord))),
        &mut r.rows,
        &mut pos,
    );
    put_varint(
        zigzag((hdr_tid(&row.h) as i64).wrapping_sub(r.prev_tid as i64)),
        &mut r.rows,
        &mut pos,
    );
    for k in 0..usize::from(row.h.ncols) {
        let kind = col_kind(row.cflags[k]);
        let isnull = (row.cflags[k] & SIFT_CDCOL_IS_NULL) != 0;
        if kind == SIFT_CELL_STR {
            if isnull {
                put_varint(STR_NULL, &mut r.rows, &mut pos);
            } else if str_again(r, row, k) {
                put_varint(STR_AGAIN, &mut r.rows, &mut pos);
            } else {
                let slen = usize::from(row.slen[k]);
                put_varint((slen as u64) << 1, &mut r.rows, &mut pos);
                r.prev_soff[k] = pos as i32;
                r.prev_slen[k] = row.slen[k];
                if slen > 0 {
                    // SAFETY: `row.s[k]` holds `slen` readable bytes.
                    let src = unsafe { slice::from_raw_parts(row.s[k], slen) };
                    r.rows[pos..pos + slen].copy_from_slice(src);
                    pos += slen;
                }
            }
        } else if isnull {
            continue;
        } else if kind == SIFT_CELL_F8 {
            let bytes = (row.v[k] as u64).to_le_bytes();
            r.rows[pos..pos + 8].copy_from_slice(&bytes);
            pos += 8;
        } else {
            put_varint(
                zigzag(row.v[k].wrapping_sub(r.prev_i[k])),
                &mut r.rows,
                &mut pos,
            );
            r.prev_i[k] = row.v[k];
        }
    }
    r.prev_ord = u32::from(row.h.row_ordinal);
    r.prev_tid = hdr_tid(&row.h);
    r.nbytes = pos as u32;
    r.nrows += 1;
}

unsafe fn run_take(r: &mut CSiftColDeltaRun, out: *mut u8) -> u32 {
    if r.nrows == 0 {
        return 0;
    }
    if r.nrows == 1 {
        let n = u32::from(r.first.rec_bytes);
        r.nrows = 0;
        // SAFETY: `out` has capacity for at least `n` bytes.
        unsafe { ptr::copy_nonoverlapping(r.single.as_ptr(), out, n as usize) };
        return n;
    }
    let mut h = r.first;
    let nrows = r.nrows as u16;
    h.flags |= SIFT_CDENT_FLAG_BATCH;
    let total = batch_bytes(r, 0);
    h.rec_bytes = total as u16;
    // SAFETY: `out` holds at least `total <= 4096` writable bytes.
    unsafe {
        ptr::write_bytes(out, 0, total);
        let mut p = out;
        ptr::write_unaligned(p.cast::<SiftColDeltaEntryHdr>(), h);
        p = p.add(size_of::<SiftColDeltaEntryHdr>());
        ptr::write_unaligned(p.cast::<u16>(), nrows);
        ptr::write_unaligned(p.add(2).cast::<u16>(), 0u16);
        p = p.add(4);
        for k in 0..usize::from(h.ncols) {
            let ch = SiftColDeltaColHdr {
                attnum: r.attnum[k],
                flags: r.cflags[k],
                pad: 0,
            };
            ptr::write_unaligned(p.cast::<SiftColDeltaColHdr>(), ch);
            p = p.add(size_of::<SiftColDeltaColHdr>());
        }
        ptr::copy_nonoverlapping(r.rows.as_ptr(), p, r.nbytes as usize);
    }
    r.nrows = 0;
    total as u32
}

/// # Safety
/// `r` and `out` (at least `SIFT_COL_DELTA_RUN_OUT_BYTES` bytes) must be valid; `rec` optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_run_feed(
    r: *mut CSiftColDeltaRun,
    rec: *const u8,
    out: *mut u8,
) -> u32 {
    // SAFETY: caller passes a valid writable `CSiftColDeltaRun`.
    let Some(run) = (unsafe { r.as_mut() }) else {
        return 0;
    };
    if rec.is_null() {
        // SAFETY: `out` has capacity for at least one record.
        return unsafe { run_take(run, out) };
    }
    // SAFETY: `rec` points to a validated single-row record.
    let (h, maybe_row) = unsafe { row_of(rec) };
    if let Some(row) = &maybe_row
        && run.nrows > 0
        && run_alike(run, row)
        && run.nrows < u32::from(u16::MAX)
        && batch_bytes(run, row_bytes(run, row)) <= SIFT_COL_DELTA_MAX_REC_BYTES
    {
        run_put(run, rec, row);
        return 0;
    }
    // SAFETY: `out` has capacity for two records (`SIFT_COL_DELTA_RUN_OUT_BYTES`).
    let mut n = unsafe { run_take(run, out) };
    if let Some(row) = &maybe_row {
        run_put(run, rec, row);
    } else {
        let len = usize::from(h.rec_bytes);
        // SAFETY: `out + n` has room for `len <= 4096` bytes.
        unsafe { ptr::copy_nonoverlapping(rec, out.add(n as usize), len) };
        n += len as u32;
    }
    n
}
