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
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_f2_manifest::col_delta::{
    SIFT_CD_ATT_TID_REMAP, SiftColDeltaColHdr, SiftColDeltaEntryHdr, cd_att_bit, cd_tid_bit,
    decode_varint_u32, decode_varint_u64, split_record,
};
pub unsafe extern "C" fn sift_col_delta_rec_rows(rec: *const u8) -> u32 {
    unsafe {
        if rec.is_null() {
            return 0;
        }
        let h = ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>());
        if (h.flags & SIFT_CDENT_FLAG_BATCH) != 0 {
            let n = ptr::read_unaligned(rec.add(size_of::<SiftColDeltaEntryHdr>()).cast::<u16>());
            u32::from(n)
        } else {
            1
        }
    }
}
pub unsafe extern "C" fn sift_col_delta_recs_init(
    it: *mut CSiftColDeltaRecs,
    p: *const u8,
    end: *const u8,
) {
    if let Some(iter) = unsafe { it.as_mut() } {
        iter.p = p;
        iter.end = end;
        iter.rows = ptr::null();
        iter.left = 0;
        iter.hdrs_only = false;
    }
}
pub unsafe extern "C" fn sift_col_delta_recs_init_hdrs(
    it: *mut CSiftColDeltaRecs,
    p: *const u8,
    end: *const u8,
) {
    unsafe {
        sift_col_delta_recs_init(it, p, end);
        if let Some(iter) = it.as_mut() {
            iter.hdrs_only = true;
        }
    }
}
pub(super) fn sift_col_delta_recs_patch(
    iter: &CSiftColDeltaRecs,
    idx: usize,
) -> CSiftColDeltaPatch {
    let col = &iter.cols[idx];
    let mut patch = CSiftColDeltaPatch {
        row_ordinal: iter.prev_ord as u16,
        attnum: col.attnum,
        flags: pack_col_flags(col.cell.isnull, col.kind),
        ..Default::default()
    };
    if !col.cell.isnull {
        if col.kind == SIFT_CELL_F8 {
            patch.val_bits = col.cell.f.to_bits();
        } else if col.kind == SIFT_CELL_STR {
            patch.val_bits = col.cell.s as usize as u64;
            patch.vlen = col.cell.slen as u16;
        } else {
            patch.val_bits = col.cell.i as u64;
        }
    }
    patch
}
pub unsafe extern "C" fn sift_col_delta_decode_move(
    it: *const CSiftColDeltaRecs,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
    out: *mut CSiftColDeltaMove,
) -> bool {
    unsafe {
        let (Some(hdr), Some(dst)) = (h.as_ref(), out.as_mut()) else {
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
            col = sift_col_delta_recs_patch(&*it, 0);
        } else {
            let next = sift_col_delta_decode_col(
                rec.add(size_of::<SiftColDeltaEntryHdr>()),
                rec.add(usize::from(hdr.rec_bytes)),
                &mut col,
            );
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
}
fn recs_open_batch(
    iter: &mut CSiftColDeltaRecs,
    record: &[u8],
    h: &SiftColDeltaEntryHdr,
) -> Option<()> {
    let ncols = usize::from(h.ncols);
    let (cols, rows) = record
        .get(BATCH_FIXED_BYTES..)?
        .split_at_checked(ncols * size_of::<SiftColDeltaColHdr>())?;
    let count = record[size_of::<SiftColDeltaEntryHdr>()..].first_chunk::<2>()?;
    iter.left = u32::from(u16::from_ne_bytes(*count));
    if iter.left == 0 || ncols > iter.cols.len() {
        return None;
    }
    iter.bh = *h;
    iter.ncols = i32::from(h.ncols);
    iter.prev_ord = u32::from(h.row_ordinal);
    iter.prev_tid = hdr_tid(h);
    for (k, ch) in cols
        .chunks_exact(size_of::<SiftColDeltaColHdr>())
        .enumerate()
    {
        iter.attnum[k] = i16::from_ne_bytes([ch[0], ch[1]]);
        iter.cflags[k] = ch[2];
        iter.prev_i[k] = 0;
        iter.prev_s[k] = ptr::null();
        iter.prev_slen[k] = 0;
    }
    iter.rows = rows.as_ptr();
    iter.rows_end = rows.as_ptr_range().end;
    Some(())
}
fn read_delta(bytes: &mut &[u8]) -> Option<i64> {
    let (n, x) = decode_varint_u64(bytes)?;
    *bytes = &bytes[n..];
    Some(unzigzag(x))
}
fn decode_batch_row(iter: &mut CSiftColDeltaRecs, mut bytes: &[u8]) -> Option<()> {
    iter.prev_ord = i64::from(iter.prev_ord).wrapping_add(read_delta(&mut bytes)?) as u32;
    iter.prev_tid = iter.prev_tid.wrapping_add_signed(read_delta(&mut bytes)?);
    for k in 0..iter.ncols as usize {
        let kind = col_kind(iter.cflags[k]);
        let mut cell = CSiftCell::default();
        if (iter.cflags[k] & SIFT_CDCOL_IS_NULL) != 0 {
            cell.isnull = true;
        } else if kind == SIFT_CELL_F8 {
            let (bits, rest) = bytes.split_first_chunk::<8>()?;
            cell.f = f64::from_ne_bytes(*bits);
            bytes = rest;
        } else if kind == SIFT_CELL_STR {
            let (n, x) = decode_varint_u32(bytes)?;
            bytes = &bytes[n..];
            if x == STR_NULL {
                cell.isnull = true;
            } else {
                if x != STR_AGAIN {
                    let (value, rest) = bytes.split_at_checked((x >> 1) as usize)?;
                    iter.prev_slen[k] = value.len() as u16;
                    iter.prev_s[k] = value.as_ptr();
                    bytes = rest;
                }
                cell.s = iter.prev_s[k].cast();
                cell.slen = u32::from(iter.prev_slen[k]);
            }
        } else {
            iter.prev_i[k] = iter.prev_i[k].wrapping_add(read_delta(&mut bytes)?);
            cell.i = iter.prev_i[k];
        }
        iter.cols[k] = CSiftColDeltaCol {
            attnum: iter.attnum[k],
            kind,
            cell,
            key_absent: false,
            group_replace: false,
        };
    }
    iter.rows = bytes.as_ptr();
    iter.left -= 1;
    Some(())
}
unsafe fn recs_row(
    iter: &mut CSiftColDeltaRecs,
    rec_out: &mut *const u8,
    h_out: &mut SiftColDeltaEntryHdr,
) -> bool {
    unsafe {
        let bytes = sift_pg_base::guard::opt_slice(
            iter.rows,
            iter.rows_end.offset_from(iter.rows) as usize,
        );
        if decode_batch_row(iter, bytes).is_none() {
            return false;
        }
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
        let n = sift_col_delta_encode(
            iter.buf.as_mut_ptr(),
            SIFT_COL_DELTA_MAX_REC_BYTES as u32,
            &target,
            iter.bh.xmin,
            iter.bh.cid,
            iter.bh.flags & !SIFT_CDENT_FLAG_BATCH,
            iter.cols.as_ptr(),
            iter.ncols,
        );
        if n == 0 {
            return false;
        }
        *h_out = ptr::read_unaligned(iter.buf.as_ptr().cast::<SiftColDeltaEntryHdr>());
        *rec_out = iter.buf.as_ptr();
        true
    }
}
pub unsafe extern "C" fn sift_col_delta_recs_next(
    it: *mut CSiftColDeltaRecs,
    rec: *mut *const u8,
    h: *mut SiftColDeltaEntryHdr,
) -> bool {
    unsafe {
        let (Some(iter), Some(rec_out), Some(h_out)) = (it.as_mut(), rec.as_mut(), h.as_mut())
        else {
            return false;
        };
        if iter.left == 0 {
            if iter.p >= iter.end {
                return false;
            }
            let bytes =
                sift_pg_base::guard::opt_slice(iter.p, iter.end.offset_from(iter.p) as usize);
            let Some((hdr, record)) = split_record(bytes) else {
                return false;
            };
            *h_out = hdr;
            iter.p = bytes[record.len()..].as_ptr();
            if (hdr.flags & SIFT_CDENT_FLAG_BATCH) == 0 {
                *rec_out = record.as_ptr();
                return true;
            }
            if recs_open_batch(iter, record, &hdr).is_none() {
                return false;
            }
        }
        recs_row(iter, rec_out, h_out)
    }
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
pub unsafe extern "C" fn sift_col_delta_batch_check(
    rec: *const u8,
    avail: u32,
    summary: *mut CSiftColDeltaBatch,
) -> *const c_char {
    unsafe {
        if rec.is_null() || (avail as usize) < size_of::<SiftColDeltaEntryHdr>() {
            return cstr_ptr(ERR_BATCH_TOO_SHORT);
        }
        let h = ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>());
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
            || rec_bytes
                < BATCH_FIXED_BYTES + usize::from(h.ncols) * size_of::<SiftColDeltaColHdr>()
        {
            return cstr_ptr(ERR_BATCH_TOO_SHORT);
        }
        let nrows = u32::from(ptr::read_unaligned(
            rec.add(size_of::<SiftColDeltaEntryHdr>()).cast::<u16>(),
        ));
        if nrows < 2 {
            return cstr_ptr(ERR_FEW_ROWS);
        }
        let mut p = rec.add(BATCH_FIXED_BYTES);
        let end = rec.add(rec_bytes);
        let (mut prev, mut remap) = (-1i16, -1i32);
        let mut col_hdrs = [SiftColDeltaColHdr::default(); SIFT_COL_DELTA_MAX_COLS_PER_REC];
        let mut sum_ref = summary.as_mut();
        for (k, ch_slot) in col_hdrs.iter_mut().take(usize::from(h.ncols)).enumerate() {
            let ch = ptr::read_unaligned(p.cast::<SiftColDeltaColHdr>());
            p = p.add(size_of::<SiftColDeltaColHdr>());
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
        let (mut tid_bloom, mut remapped_tid) = (0u64, 0u64);
        let mut seen_str = [false; SIFT_COL_DELTA_MAX_COLS_PER_REC];
        for r in 0..nrows {
            let Some((p1, x_ord)) = get_varint64_n(p, end) else {
                return cstr_ptr(ERR_BATCH_ROW);
            };
            if (r == 0 && x_ord != 0) || x_ord >= 2 * (SIFT_COL_DELTA_MAX_ROW_ORDINAL as u64) {
                return cstr_ptr(ERR_BATCH_ROW);
            }
            ord += unzigzag(x_ord);
            let Some((mut p2, x_tid)) = get_varint64_n(p1, end) else {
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
                    p2 = p2.add(size_of::<f64>());
                } else if kind == SIFT_CELL_STR {
                    let Some((next, x)) = get_varint32_n(p2, end) else {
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
                        p2 = p2.add(slen);
                    }
                    seen_str[k] = true;
                } else {
                    let Some((next, x)) = get_varint64_n(p2, end) else {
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
            if *p.add(i) != 0 {
                return cstr_ptr(ERR_PAD);
            }
        }
        if let Some(s) = sum_ref {
            s.tid_bloom |= tid_bloom;
        }
        ptr::null()
    }
}
pub unsafe extern "C" fn sift_col_delta_run_init(r: *mut CSiftColDeltaRun) {
    if let Some(run) = unsafe { r.as_mut() } {
        run.nrows = 0;
        run.nbytes = 0;
    }
}
struct DecodedRow<'a> {
    h: SiftColDeltaEntryHdr,
    attnum: [i16; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    cflags: [u8; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    v: [i64; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    s: [&'a [u8]; SIFT_COL_DELTA_MAX_COLS_PER_REC],
}
fn row_of(rec: &[u8], h: SiftColDeltaEntryHdr) -> Option<DecodedRow<'_>> {
    if (h.flags & !SIFT_CDENT_BATCH_FLAGS) != 0 || h.ncols == 0 {
        return None;
    }
    let mut row = DecodedRow {
        h,
        attnum: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
        cflags: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
        v: [0; SIFT_COL_DELTA_MAX_COLS_PER_REC],
        s: [&[]; SIFT_COL_DELTA_MAX_COLS_PER_REC],
    };
    let mut bytes = rec.get(size_of::<SiftColDeltaEntryHdr>()..)?;
    for k in 0..usize::from(h.ncols) {
        let (col, string) = super::col_delta::decode_col(&mut bytes)?;
        if (col.flags & (SIFT_CDCOL_HAS_TAG | SIFT_CDCOL_KEY_ABSENT | SIFT_CDCOL_GROUP_REPLACE))
            != 0
        {
            return None;
        }
        row.attnum[k] = col.attnum;
        row.cflags[k] = col.flags;
        if (col.flags & SIFT_CDCOL_IS_NULL) != 0 {
            continue;
        }
        if col_kind(col.flags) == SIFT_CELL_STR {
            row.s[k] = string;
        } else {
            row.v[k] = col.val_bits as i64;
        }
    }
    Some(row)
}
fn run_alike(r: &CSiftColDeltaRun, row: &DecodedRow<'_>) -> bool {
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
fn str_again(r: &CSiftColDeltaRun, row: &DecodedRow<'_>, k: usize) -> bool {
    let Ok(off) = usize::try_from(r.prev_soff[k]) else {
        return false;
    };
    let len = usize::from(r.prev_slen[k]);
    &r.rows[off..off + len] == row.s[k]
}
fn batch_bytes(r: &CSiftColDeltaRun, extra: usize) -> usize {
    align8(
        BATCH_FIXED_BYTES
            + usize::from(r.first.ncols) * size_of::<SiftColDeltaColHdr>()
            + (r.nbytes as usize)
            + extra,
    )
}
fn row_bytes(r: &CSiftColDeltaRun, row: &DecodedRow<'_>) -> usize {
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
                varint_len((row.s[k].len() as u64) << 1) as usize + row.s[k].len()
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
fn run_put(r: &mut CSiftColDeltaRun, rec: &[u8], row: &DecodedRow<'_>) {
    if r.nrows == 0 {
        r.nbytes = 0;
        r.first = row.h;
        r.single[..rec.len()].copy_from_slice(rec);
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
                let slen = row.s[k].len();
                put_varint((slen as u64) << 1, &mut r.rows, &mut pos);
                r.prev_soff[k] = pos as i32;
                r.prev_slen[k] = slen as u16;
                r.rows[pos..pos + slen].copy_from_slice(row.s[k]);
                pos += slen;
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
    unsafe {
        if r.nrows == 0 {
            return 0;
        }
        if r.nrows == 1 {
            let n = u32::from(r.first.rec_bytes);
            r.nrows = 0;
            sift_pg_base::guard::copy_opt(r.single.as_ptr(), out, n as usize);
            return n;
        }
        let (mut h, nrows) = (r.first, r.nrows as u16);
        h.flags |= SIFT_CDENT_FLAG_BATCH;
        let total = batch_bytes(r, 0);
        h.rec_bytes = total as u16;
        {
            sift_pg_base::zero::zero_slice(out, total);
            let bytes = sift_pg_base::guard::opt_slice_mut(out, total);
            h.encode(bytes);
            let count = size_of::<SiftColDeltaEntryHdr>();
            bytes[count..count + 2].copy_from_slice(&nrows.to_ne_bytes());
            let mut at = BATCH_FIXED_BYTES;
            for k in 0..usize::from(h.ncols) {
                bytes[at..at + 2].copy_from_slice(&r.attnum[k].to_ne_bytes());
                bytes[at + 2] = r.cflags[k];
                at += size_of::<SiftColDeltaColHdr>();
            }
            let n = r.nbytes as usize;
            bytes[at..at + n].copy_from_slice(&r.rows[..n]);
        }
        r.nrows = 0;
        total as u32
    }
}
pub unsafe extern "C" fn sift_col_delta_run_feed(
    r: *mut CSiftColDeltaRun,
    rec: *const u8,
    out: *mut u8,
) -> u32 {
    unsafe {
        let Some(run) = r.as_mut() else {
            return 0;
        };
        if rec.is_null() {
            return run_take(run, out);
        }
        let h = ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>());
        let bytes = sift_pg_base::guard::opt_slice(rec, usize::from(h.rec_bytes));
        let maybe_row = row_of(bytes, h);
        if let Some(row) = &maybe_row
            && run.nrows > 0
            && run_alike(run, row)
            && run.nrows < u32::from(u16::MAX)
            && batch_bytes(run, row_bytes(run, row)) <= SIFT_COL_DELTA_MAX_REC_BYTES
        {
            run_put(run, bytes, row);
            return 0;
        }
        let mut n = run_take(run, out);
        if let Some(row) = &maybe_row {
            run_put(run, bytes, row);
        } else {
            let len = usize::from(h.rec_bytes);
            sift_pg_base::guard::copy_opt(rec, out.add(n as usize), len);
            n += len as u32;
        }
        n
    }
}
