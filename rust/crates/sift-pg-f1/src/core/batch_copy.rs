//! C-ABI FFI exports for Format 1 batch row addition, reading, copying, and merging.

use core::ffi::c_int;
use core::mem::{MaybeUninit, size_of};
use core::{ptr, slice};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR,
    SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::f8_from_key;
use sift_col_api::format::SIFT_COL_DICT_MAX_BYTES;
use sift_host::SiftError;

use crate::core::batch::{
    ElemBlockHeader, SiftColRowC, SiftColRowRefC, batch_check_key_inner, batch_check_keys_inner,
    batch_group_end_inner, batch_reserve_rows_inner, batch_row_begin_inner, bitmap_set_inner,
    bitmap_set_range, intern_checked, key_to_tid, leaf_fits_inner, put_value_inner,
    sift_cbatch_set_ver, str_record_inner, tid_to_key, vals_put_inner, vals_reserve_inner,
};
use crate::core::{SiftColBatchC, bit_test};
use crate::table::col::dict::{SiftColValueC, cdict_len};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::host_helpers::{host_alloc, host_free};

/// Rust backend for `sift_cfound_put`.
///
/// # Safety
/// `view` and `v` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cfound_put(
    view: *mut SiftColBatchC,
    leaf: c_int,
    v: *const SiftColValueC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        if view.is_null() || v.is_null() || leaf < 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `view` and `v`.
        put_value_inner(unsafe { &mut *view }, leaf as usize, unsafe { &*v })
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// Checks whether no slot carries `SIFT_COLTAG_UNSURE` (`sift_cbatch_kinds_exact`).
///
/// # Safety
/// `b` must be valid.
pub unsafe fn sift_cbatch_kinds_exact(b: *const SiftColBatchC) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if b.is_null() {
            return true;
        }
        let br = &*b;
        let ncols = (*br.schema).ncols.max(0) as usize;
        for cv in opt_slice(br.col, ncols) {
            if !cv.otag.is_null() && cv.n > 0 {
                let tags = slice::from_raw_parts(cv.otag, cv.n as usize);
                if tags.contains(&SIFT_COLTAG_UNSURE) {
                    return false;
                }
            }
        }
        true
    }
}

/// Rust backend for `sift_cbatch_add_ver` (and `sift_cbatch_add`).
///
/// # Safety
/// `b` and `row` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cbatch_add_ver(
    b: *mut SiftColBatchC,
    row: *const SiftColRowC,
    xmin: u32,
    cmin: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if b.is_null() || row.is_null() {
                return Ok(());
            }
            let (br, rr) = (&mut *b, &*row);
            batch_row_begin_inner(br, tid_to_key(rr.tid))?;
            let sr = &*br.schema;
            let ncols = sr.ncols.max(0) as usize;
            let cols = slice::from_raw_parts(sr.cols, ncols);
            let values = opt_slice(rr.val, ncols);
            for (id, (col, v)) in cols.iter().zip(values).enumerate() {
                if col.parent >= 0 {
                    continue;
                }
                put_value_inner(br, id, v)?;
                if col.kind != SIFT_COLK_GROUP {
                    continue;
                }
                let count = if !v.isnull && !v.overflow {
                    let cnt = v.v as i64;
                    if cnt < 0 || cnt > i64::from(i32::MAX) {
                        return Err(SiftError::InvalidParam {
                            msg: format!("sift_col: array of {cnt} elements"),
                        });
                    }
                    cnt as u32
                } else {
                    0
                };
                batch_group_end_inner(br, id, count);
                for (c, cdef) in cols.iter().enumerate().skip(id + 1) {
                    if i32::from(cdef.parent) == (id as i32) {
                        let elems = *rr.elem.add(c);
                        for elem in opt_slice(elems, count as usize) {
                            put_value_inner(br, c, elem)?;
                        }
                    }
                }
            }
            if br.hasver || xmin != 0 {
                sift_cbatch_set_ver(b, br.nrows, xmin, cmin);
            }
            br.nrows += 1;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// Reads slot `slot` of leaf `col` into `*v` (`sift_cbatch_value`).
///
/// # Safety
/// `b` and `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_value(
    b: *const SiftColBatchC,
    col: c_int,
    slot: u32,
    v: *mut SiftColValueC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if b.is_null() || v.is_null() || col < 0 {
            return;
        }
        ptr::write_bytes(v, 0, 1);
        let br = &*b;
        let vals = &*br.col.add(col as usize);
        let (key, vr) = (*vals.key.add(slot as usize), &mut *v);
        vr.isnull = bit_test(vals.nulls, slot);
        vr.overflow = bit_test(vals.ovf, slot);
        vr.tag = if !vals.otag.is_null() {
            *vals.otag.add(slot as usize)
        } else {
            SIFT_COLTAG_UNKNOWN
        };
        if vr.isnull {
            return;
        }
        let store = (*(*br.schema).cols.add(col as usize)).store;
        match store {
            SIFT_COLS_INT => vr.v = key as usize,
            SIFT_COLS_STR => {
                let d = &**br.dict.add(col as usize);
                let off = (*d.off.add(key as usize)) as usize;
                vr.v = d.bytes.add(off) as usize;
                vr.len = cdict_len(d, key as u32);
            }
            SIFT_COLS_VAR => {
                let off = (*vals.voff.add(slot as usize)) as usize;
                vr.v = vals.vb.add(off) as usize;
                vr.len = key as u32;
            }
            _ => vr.v = f8_from_key(key).to_bits() as usize,
        }
    }
}

/// Fills `row` with row `r` of batch `b` (`sift_cbatch_row`).
///
/// # Safety
/// `b` and `row` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_row(b: *const SiftColBatchC, r: u32, row: *mut SiftColRowC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if b.is_null() || row.is_null() {
            return;
        }
        let br = &*b;
        let sr = &*br.schema;
        let ncols = sr.ncols.max(0) as usize;
        let rr = &mut *row;
        if rr.val.is_null() {
            rr.val = host_alloc(br.mcxt, ncols.max(1) * size_of::<SiftColValueC>(), 8, true)
                .cast::<SiftColValueC>();
            rr.elem = host_alloc(
                br.mcxt,
                (ncols + 1) * size_of::<*mut SiftColValueC>(),
                8,
                true,
            )
            .cast::<*mut SiftColValueC>();
        }
        rr.ncols = sr.ncols;
        rr.tid = key_to_tid(*br.keys.add(r as usize));
        let (cols, columns) = (
            slice::from_raw_parts(sr.cols, ncols),
            opt_slice(br.col, ncols),
        );
        let span = |id: usize| {
            let offsets = opt_slice(columns[id].eoff, br.nrows as usize + 1);
            offsets[r as usize]..offsets[r as usize + 1]
        };
        let children = |id: usize| {
            cols.iter()
                .enumerate()
                .skip(id + 1)
                .filter(move |(_, col)| i32::from(col.parent) == id as i32)
        };
        let mut total = 0usize;
        for (id, col) in cols.iter().enumerate() {
            if col.kind == SIFT_COLK_GROUP {
                let count = children(id).count();
                if count > 0 {
                    total += count * span(id).len();
                }
            }
        }
        let (elems, block) = slice::from_raw_parts_mut(rr.elem, ncols + 1).split_at_mut(ncols);
        let cur_blk_v = block[0];
        let need_alloc = total > 0
            && (cur_blk_v.is_null() || {
                let hdr = &*(cur_blk_v
                    .byte_sub(size_of::<ElemBlockHeader>())
                    .cast::<ElemBlockHeader>());
                hdr.cap < total
            });
        if need_alloc {
            if !cur_blk_v.is_null() {
                host_free(cur_blk_v.byte_sub(size_of::<ElemBlockHeader>()));
            }
            let cap = total.max(16);
            let bytes = size_of::<ElemBlockHeader>() + cap * size_of::<SiftColValueC>();
            let raw = host_alloc(br.mcxt, bytes, 8, false).cast::<u8>();

            (*raw.cast::<ElemBlockHeader>()).cap = cap;
            block[0] = raw
                .add(size_of::<ElemBlockHeader>())
                .cast::<SiftColValueC>();
        }
        let mut remaining = opt_slice_mut(block[0].cast::<MaybeUninit<SiftColValueC>>(), total);
        let values = opt_slice_mut(rr.val, ncols);
        elems.fill(ptr::null_mut());
        for (id, (cdef, value)) in cols.iter().zip(values).enumerate() {
            if cdef.parent >= 0 {
                *value = core::mem::zeroed();
                value.isnull = true;
                continue;
            }
            sift_cbatch_value(b, id as c_int, r, value);
            if cdef.kind == SIFT_COLK_GROUP {
                let range = span(id);
                for (c, _) in children(id) {
                    let (slots, rest) = remaining.split_at_mut(range.len());
                    elems[c] = if total == 0 {
                        block[0]
                    } else {
                        slots.as_mut_ptr().cast()
                    };
                    for (slot, row) in slots.iter_mut().zip(range.clone()) {
                        sift_cbatch_value(b, c as c_int, row, slot.as_mut_ptr());
                    }
                    remaining = rest;
                }
            }
        }
    }
}

/// Frees buffers allocated by `sift_cbatch_row` (`sift_cbatch_row_free`).
///
/// # Safety
/// `row` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_row_free(row: *mut SiftColRowC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if row.is_null() {
            return;
        }
        let rr = &mut *row;
        if rr.val.is_null() {
            return;
        }
        let ncols = rr.ncols.max(0) as usize;
        let blk_v = *rr.elem.add(ncols);
        if !blk_v.is_null() {
            host_free(blk_v.byte_sub(size_of::<ElemBlockHeader>()));
        }

        host_free(rr.elem);
        host_free(rr.val);
        ptr::write_bytes(row, 0, 1);
    }
}

fn copy_slot_inner(
    dst: &mut SiftColBatchC,
    src: &SiftColBatchC,
    id: usize,
    slot: u32,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let store = (*(*dst.schema).cols.add(id)).store;
        if matches!(store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8) {
            let sv = &*src.col.add(id);
            let ovf = bit_test(sv.ovf, slot);
            let isnull = ovf || bit_test(sv.nulls, slot);
            let tag = if !sv.otag.is_null() {
                *sv.otag.add(slot as usize)
            } else {
                SIFT_COLTAG_UNKNOWN
            };
            let key = *sv.key.add(slot as usize);
            let mcxt = dst.mcxt;
            let dv = &mut *dst.col.add(id);
            vals_put_inner(mcxt, dv, key, isnull, ovf, tag);
            Ok(())
        } else {
            let mut val = SiftColValueC {
                v: 0,
                len: 0,
                lo: 0,
                isnull: false,
                overflow: false,
                xp: ptr::null(),
                xplen: 0,
                tag: 0,
            };
            sift_cbatch_value(src, id as c_int, slot, &mut val);
            put_value_inner(dst, id, &val)
        }
    }
}

fn copy_str_rows(
    dst: &mut SiftColBatchC,
    rows: impl ExactSizeIterator<Item = SiftColRowRefC>,
    id: usize,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        use std::collections::HashMap;
        let n = rows.len() as u32;
        let mut maps: HashMap<usize, Vec<i64>> = HashMap::new();
        let mcxt = dst.mcxt;
        vals_reserve_inner(mcxt, &mut *dst.col.add(id), n);
        let ddict = *dst.dict.add(id);
        let dict_bytes_lim = SIFT_COL_DICT_MAX_BYTES as u64;
        for rr in rows {
            let src = &*rr.b;
            let sv = &*src.col.add(id);
            let r = rr.row;
            let mut ovf = bit_test(sv.ovf, r);
            let mut isnull = ovf || bit_test(sv.nulls, r);
            let mut tag = if !sv.otag.is_null() {
                *sv.otag.add(r as usize)
            } else {
                SIFT_COLTAG_UNKNOWN
            };
            let mut key = 0i64;
            if !isnull {
                let sdict = *src.dict.add(id);
                let sn = (*sdict).n as usize;
                let to = maps
                    .entry(sdict as usize)
                    .or_insert_with(|| vec![-1i64; sn.max(1)]);
                let skey = (*sv.key.add(r as usize)) as usize;
                key = to[skey];
                if key < 0 {
                    let mut len = 0u32;
                    let s = sift_cdict_str(sdict, skey as u32, &mut len);
                    if leaf_fits_inner(dst, id, s.cast::<u8>(), len) {
                        let code = intern_checked(ddict, s.cast::<u8>(), len)?;
                        key = i64::from(code);
                        to[skey] = key;
                    }
                } else {
                    let (dlong, dnbytes) = ((*dst.col.add(id)).str_long, (*ddict).nbytes as u64);
                    if dlong || dnbytes > dict_bytes_lim {
                        let clen = cdict_len(&*ddict, key as u32);
                        if !leaf_fits_inner(dst, id, ptr::null(), clen) {
                            key = -1;
                        }
                    }
                }
                if key < 0 {
                    key = 0;
                    isnull = true;
                    ovf = true;
                    tag = SIFT_COLTAG_UNKNOWN;
                } else {
                    let clen = cdict_len(&*ddict, key as u32);
                    str_record_inner(dst, id, clen);
                }
            }
            if isnull || ovf || tag != SIFT_COLTAG_UNKNOWN {
                vals_put_inner(mcxt, &mut *dst.col.add(id), key, isnull, ovf, tag);
            } else {
                let dv = &mut *dst.col.add(id);
                *dv.key.add(dv.n as usize) = key;
                dv.n += 1;
            }
        }
        Ok(())
    }
}

fn batch_copy_rows_inner(
    dst: &mut SiftColBatchC,
    rows: impl ExactSizeIterator<Item = SiftColRowRefC> + Clone,
    scope_leaf: c_int,
    scope_key: i64,
    kept: Option<&[bool]>,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let sr = &*dst.schema;
        let ncols = sr.ncols.max(0) as usize;
        let cols = slice::from_raw_parts(sr.cols, ncols);
        let n = rows.len() as u32;
        let base = dst.nrows;
        let mcxt = dst.mcxt;

        batch_reserve_rows_inner(dst, n);
        for (i, rr) in rows.clone().enumerate() {
            *dst.keys.add((base as usize) + i) = *(*rr.b).keys.add(rr.row as usize);
        }
        batch_check_keys_inner(dst, n, dst.keyed)?;

        let mut keep = kept.unwrap_or_default().iter();
        for (id, cdef) in cols.iter().enumerate() {
            let is_kept = keep.next().copied().unwrap_or(true);
            if cdef.parent >= 0 {
                continue;
            }
            let scoped = id as c_int == scope_leaf;
            if scoped || (!is_kept && cdef.kind != SIFT_COLK_GROUP && cdef.store != SIFT_COLS_VAR) {
                let dv = &mut *dst.col.add(id);
                vals_reserve_inner(mcxt, dv, n);
                let keys = opt_slice_mut(
                    dv.key.add(dv.n as usize).cast::<MaybeUninit<i64>>(),
                    rows.len(),
                );
                keys.fill(MaybeUninit::new(if scoped { scope_key } else { 0 }));
                if !scoped {
                    bitmap_set_range(mcxt, &mut dv.nulls, dv.cap, dv.n, n);
                }
                dv.n += n;
            } else if is_kept
                && cdef.kind != SIFT_COLK_GROUP
                && matches!(cdef.store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8)
            {
                let dv = &mut *dst.col.add(id);
                vals_reserve_inner(mcxt, dv, n);
                for (i, rr) in rows.clone().enumerate() {
                    let sv = &*(*rr.b).col.add(id);
                    let r = rr.row;
                    let di = dv.n + (i as u32);
                    *dv.key.add(di as usize) = *sv.key.add(r as usize);
                    if sv.nulls.is_null() && sv.ovf.is_null() && sv.otag.is_null() {
                        continue;
                    }
                    let ovf = bit_test(sv.ovf, r);
                    if ovf || bit_test(sv.nulls, r) {
                        bitmap_set_inner(mcxt, &mut dv.nulls, dv.cap, di);
                    }
                    if ovf {
                        bitmap_set_inner(mcxt, &mut dv.ovf, dv.cap, di);
                    }
                    if !sv.otag.is_null() {
                        let t = *sv.otag.add(r as usize);
                        if t != SIFT_COLTAG_UNKNOWN {
                            if dv.otag.is_null() {
                                dv.otag = host_alloc(mcxt, dv.cap as usize, 1, true).cast::<u8>();
                            }
                            *dv.otag.add(di as usize) = t;
                        }
                    }
                }
                dv.n += n;
            } else if n > 1
                && is_kept
                && cdef.store == SIFT_COLS_STR
                && cdef.kind != SIFT_COLK_GROUP
            {
                copy_str_rows(dst, rows.clone(), id)?;
            } else {
                let null_val = SiftColValueC {
                    v: 0,
                    len: 0,
                    lo: 0,
                    isnull: true,
                    overflow: false,
                    xp: ptr::null(),
                    xplen: 0,
                    tag: 0,
                };
                for (i, rr) in rows.clone().enumerate() {
                    let src = &*rr.b;
                    let r = rr.row;
                    dst.nrows = base + (i as u32);
                    if !is_kept {
                        put_value_inner(dst, id, &null_val)?;
                    } else {
                        copy_slot_inner(dst, src, id, r)?;
                    }
                    if cdef.kind != SIFT_COLK_GROUP {
                        continue;
                    }
                    let seoff = (*src.col.add(id)).eoff;
                    let first = *seoff.add(r as usize);
                    let count = if !is_kept {
                        0
                    } else {
                        let next_off = *seoff.add(r as usize + 1);
                        next_off - first
                    };
                    batch_group_end_inner(dst, id, count);
                    for (c, ch) in cols.iter().enumerate().skip(id + 1) {
                        if i32::from(ch.parent) == id as i32 {
                            for j in 0..count {
                                copy_slot_inner(dst, src, c, first + j)?;
                            }
                        }
                    }
                }
            }
        }
        for (i, rr) in rows.clone().enumerate() {
            let src = &*rr.b;
            let xmin = if src.hasver {
                *src.xmin.add(rr.row as usize)
            } else {
                0
            };
            if dst.hasver || xmin != 0 {
                let cmin = if src.hasver {
                    *src.cmin.add(rr.row as usize)
                } else {
                    0
                };
                sift_cbatch_set_ver(dst, base + (i as u32), xmin, cmin);
            }
        }
        dst.nrows = base + n;
        Ok(())
    }
}

/// Rust backend for `sift_cbatch_add_scoped_rows` (and `add_from`, `add_scoped`).
///
/// # Safety
/// `dst` and `rref` must be valid; `kept` null or covers `schema.ncols`; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cbatch_add_scoped_rows(
    dst: *mut SiftColBatchC,
    rref: *const SiftColRowRefC,
    stride: usize,
    n: u32,
    scope_leaf: c_int,
    scope_key: i64,
    kept: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        if dst.is_null() || rref.is_null() || n == 0 {
            return Ok(());
        }
        // SAFETY: each strided address points at a row reference, with arbitrary padding between rows.
        let rows = (0..n as usize).map(|i| unsafe { *rref.byte_add(i * stride) });
        let dst = unsafe { &mut *dst };
        let kept = (!kept.is_null())
            .then(|| unsafe { opt_slice(kept, (*dst.schema).ncols.max(0) as usize) });
        batch_copy_rows_inner(dst, rows, scope_leaf, scope_key, kept)
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

fn batch_copy_run(
    dst: &mut SiftColBatchC,
    src: &SiftColBatchC,
    r: u32,
    len: u32,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mcxt = dst.mcxt;
        batch_reserve_rows_inner(dst, len);
        let keys = slice::from_raw_parts(src.keys.add(r as usize), len as usize);
        let mut prev = opt_slice(dst.keys, dst.nrows as usize).last().copied();
        for &key in keys {
            batch_check_key_inner(dst, key, prev.is_none(), prev.unwrap_or_default())?;
            prev = Some(key);
        }
        sift_pg_base::guard::write_slice(dst.keys.add(dst.nrows as usize), keys);
        let ncols = (*dst.schema).ncols.max(0) as usize;
        let (source, target) = (opt_slice(src.col, ncols), opt_slice_mut(dst.col, ncols));
        for (sv, dv) in source.iter().zip(target) {
            vals_reserve_inner(mcxt, dv, len);

            let values = slice::from_raw_parts(sv.key.add(r as usize), len as usize);
            sift_pg_base::guard::write_slice(dv.key.add(dv.n as usize), values);

            for k in 0..len {
                let ovf = bit_test(sv.ovf, r + k);
                if ovf || bit_test(sv.nulls, r + k) {
                    bitmap_set_inner(mcxt, &mut dv.nulls, dv.cap, dv.n + k);
                }
                if ovf {
                    bitmap_set_inner(mcxt, &mut dv.ovf, dv.cap, dv.n + k);
                }
                if !sv.otag.is_null() {
                    let t = *sv.otag.add((r + k) as usize);
                    if t != SIFT_COLTAG_UNKNOWN {
                        if dv.otag.is_null() {
                            dv.otag = host_alloc(mcxt, dv.cap as usize, 1, true).cast::<u8>();
                        }
                        *dv.otag.add((dv.n + k) as usize) = t;
                    }
                }
            }
            dv.n += len;
        }
        for k in 0..len {
            let xmin = if src.hasver {
                *src.xmin.add((r + k) as usize)
            } else {
                0
            };
            if dst.hasver || xmin != 0 {
                let cmin = if src.hasver {
                    *src.cmin.add((r + k) as usize)
                } else {
                    0
                };
                sift_cbatch_set_ver(dst, dst.nrows + k, xmin, cmin);
            }
        }
        dst.nrows += len;
        Ok(())
    }
}

/// Rust backend for `sift_cbatch_merge`.
///
/// # Safety
/// `dst` and `src[0..nsrc]` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cbatch_merge(
    dst: *mut SiftColBatchC,
    src: *const *mut SiftColBatchC,
    nsrc: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if dst.is_null() || src.is_null() || nsrc <= 0 {
                return Ok(());
            }
            let dr = &mut *dst;
            let ns = nsrc as usize;
            let (srcs, sr) = (slice::from_raw_parts(src, ns), &*dr.schema);
            let ncols = sr.ncols.max(0) as usize;
            let cols = slice::from_raw_parts(sr.cols, ncols);
            let runs = cols.iter().all(|c| {
                c.parent < 0
                    && c.kind != SIFT_COLK_GROUP
                    && matches!(c.store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8)
            });
            let mut pos = vec![0u32; ns];
            loop {
                let mut first: Option<usize> = None;
                let mut min = 0u64;
                let mut next = u64::MAX;
                for i in 0..ns {
                    let sb = &*srcs[i];
                    if pos[i] < sb.nrows {
                        let k = *sb.keys.add(pos[i] as usize);
                        if first.is_none() || k < min {
                            first = Some(i);
                            min = k;
                        }
                    }
                }
                let Some(fi) = first else {
                    break;
                };
                let fb = &*srcs[fi];
                if runs {
                    let mut len = 1u32;
                    for i in 0..ns {
                        if i != fi {
                            let sb = &*srcs[i];
                            if pos[i] < sb.nrows {
                                let k = *sb.keys.add(pos[i] as usize);
                                next = next.min(k);
                            }
                        }
                    }
                    while pos[fi] + len < fb.nrows && *fb.keys.add((pos[fi] + len) as usize) < next
                    {
                        len += 1;
                    }
                    if len > 1 && min < next {
                        batch_copy_run(dr, fb, pos[fi], len)?;
                        pos[fi] += len;
                        continue;
                    }
                }
                let rref = SiftColRowRefC {
                    b: srcs[fi],
                    row: pos[fi],
                };
                batch_copy_rows_inner(dr, core::iter::once(rref), -1, 0, None)?;
                for i in 0..ns {
                    let sb = &*srcs[i];
                    if pos[i] < sb.nrows && *sb.keys.add(pos[i] as usize) == min {
                        pos[i] += 1;
                    }
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
