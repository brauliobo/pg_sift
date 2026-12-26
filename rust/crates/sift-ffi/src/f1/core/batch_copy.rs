//! C-ABI FFI exports for Format 1 batch row addition, reading, copying, and merging.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::col::SIFT_COLTAG_UNSURE;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::f8_from_key;
use sift_col_api::format::SIFT_COL_DICT_MAX_BYTES;
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::{SiftColValueC, cdict_len};
use crate::am_table_ffi::f1_dict_order::sift_cdict_str;
use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::ffi_guard;
use crate::f1::core::batch::{
    ElemBlockHeader, SiftColRowC, SiftColRowRefC, batch_check_key_inner, batch_check_keys_inner,
    batch_group_end_inner, batch_reserve_rows_inner, batch_row_begin_inner, bitmap_set_inner,
    bitmap_set_range, intern_checked, key_to_tid, leaf_fits_inner, put_value_inner,
    sift_cbatch_set_ver, str_record_inner, tid_to_key, vals_put_inner, vals_reserve_inner,
};
use crate::f1::core::{SiftColBatchC, bit_test};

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
    ffi_guard!(err, {
        if view.is_null() || v.is_null() || leaf < 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `view` and `v`.
        put_value_inner(unsafe { &mut *view }, leaf as usize, unsafe { &*v })
    })
}

/// Checks whether no slot carries `SIFT_COLTAG_UNSURE` (`sift_cbatch_kinds_exact`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_kinds_exact(b: *const SiftColBatchC) -> bool {
    if b.is_null() {
        return true;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &*b };
    // SAFETY: `br.schema` is valid.
    let ncols = unsafe { (*br.schema).ncols }.max(0) as usize;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let cv = unsafe { &*br.col.add(c) };
        if !cv.otag.is_null() && cv.n > 0 {
            // SAFETY: `cv.otag` has `cv.n` readable bytes.
            let tags = unsafe { slice::from_raw_parts(cv.otag, cv.n as usize) };
            if tags.contains(&SIFT_COLTAG_UNSURE) {
                return false;
            }
        }
    }
    true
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
    ffi_guard!(err, {
        if b.is_null() || row.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `b` and `row`.
        let br = unsafe { &mut *b };
        // SAFETY: `row` is valid.
        let rr = unsafe { &*row };
        batch_row_begin_inner(br, tid_to_key(rr.tid))?;
        // SAFETY: `br.schema` is valid.
        let sr = unsafe { &*br.schema };
        let ncols = sr.ncols.max(0) as usize;
        // SAFETY: `sr.cols` has `ncols` entries.
        let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
        for id in 0..ncols {
            if cols[id].parent >= 0 {
                continue;
            }
            // SAFETY: `rr.val` has `ncols` entries.
            let v = unsafe { &*rr.val.add(id) };
            put_value_inner(br, id, v)?;
            if cols[id].kind != SIFT_COLK_GROUP {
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
                    // SAFETY: `rr.elem[c]` has `count` entries when `count > 0`.
                    let elems = unsafe { *rr.elem.add(c) };
                    for j in 0..(count as usize) {
                        // SAFETY: `j < count`.
                        put_value_inner(br, c, unsafe { &*elems.add(j) })?;
                    }
                }
            }
        }
        if br.hasver || xmin != 0 {
            // SAFETY: `b` is valid and `br.nrows < br.rowcap`.
            unsafe { sift_cbatch_set_ver(b, br.nrows, xmin, cmin) };
        }
        br.nrows += 1;
        Ok(())
    })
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
    if b.is_null() || v.is_null() || col < 0 {
        return;
    }
    // SAFETY: `v` is writable; zero-initialize.
    unsafe { ptr::write_bytes(v, 0, 1) };
    // SAFETY: caller guarantees valid `b` and `col < schema.ncols`.
    let br = unsafe { &*b };
    // SAFETY: `col < ncols`.
    let vals = unsafe { &*br.col.add(col as usize) };
    // SAFETY: `slot < vals.n`.
    let key = unsafe { *vals.key.add(slot as usize) };
    // SAFETY: `v` is writable.
    let vr = unsafe { &mut *v };
    // SAFETY: `vals.nulls`/`vals.ovf` cover `slot` when non-null.
    vr.isnull = unsafe { bit_test(vals.nulls, slot) };
    // SAFETY: `vals.ovf` covers `slot` when non-null.
    vr.overflow = unsafe { bit_test(vals.ovf, slot) };
    vr.tag = if !vals.otag.is_null() {
        // SAFETY: `slot < vals.cap`.
        unsafe { *vals.otag.add(slot as usize) }
    } else {
        SIFT_COLTAG_UNKNOWN
    };
    if vr.isnull {
        return;
    }
    // SAFETY: `br.schema` and `cols[col]` are valid.
    let store = unsafe { (*(*br.schema).cols.add(col as usize)).store };
    match store {
        SIFT_COLS_INT => vr.v = key as usize,
        SIFT_COLS_STR => {
            // SAFETY: `br.dict[col]` is valid.
            let d = unsafe { &**br.dict.add(col as usize) };
            // SAFETY: `key` is a valid code in `d`.
            let off = unsafe { *d.off.add(key as usize) } as usize;
            // SAFETY: `off` is within `d.bytes`.
            vr.v = unsafe { d.bytes.add(off) } as usize;
            // SAFETY: `key < d.n`.
            vr.len = unsafe { cdict_len(d, key as u32) };
        }
        SIFT_COLS_VAR => {
            // SAFETY: `vals.voff` has `vals.n + 1` entries.
            let off = unsafe { *vals.voff.add(slot as usize) } as usize;
            // SAFETY: `off` is within `vals.vb`.
            vr.v = unsafe { vals.vb.add(off) } as usize;
            vr.len = key as u32;
        }
        _ => vr.v = f8_from_key(key).to_bits() as usize,
    }
}

/// Fills `row` with row `r` of batch `b` (`sift_cbatch_row`).
///
/// # Safety
/// `b` and `row` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_row(b: *const SiftColBatchC, r: u32, row: *mut SiftColRowC) {
    if b.is_null() || row.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b` and `row`.
    let br = unsafe { &*b };
    // SAFETY: `br.schema` is valid.
    let sr = unsafe { &*br.schema };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `row` is writable.
    let rr = unsafe { &mut *row };
    if rr.val.is_null() {
        // SAFETY: allocates `val` and `elem` arrays in `br.mcxt`.
        rr.val = unsafe { host_alloc(br.mcxt, ncols.max(1) * size_of::<SiftColValueC>(), 8, true) }
            .cast::<SiftColValueC>();
        // SAFETY: allocates `elem[ncols + 1]` in `br.mcxt`.
        rr.elem = unsafe {
            host_alloc(
                br.mcxt,
                (ncols + 1) * size_of::<*mut SiftColValueC>(),
                8,
                true,
            )
        }
        .cast::<*mut SiftColValueC>();
    }
    rr.ncols = sr.ncols;
    // SAFETY: `r < br.nrows`.
    rr.tid = key_to_tid(unsafe { *br.keys.add(r as usize) });
    // SAFETY: `sr.cols` has `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let mut total = 0usize;
    for id in 0..ncols {
        if cols[id].kind == SIFT_COLK_GROUP {
            let nchild = cols[id + 1..]
                .iter()
                .filter(|c| i32::from(c.parent) == id as i32)
                .count();
            if nchild > 0 {
                // SAFETY: `br.col[id].eoff` has `br.nrows + 1` entries.
                let eoff = unsafe { (*br.col.add(id)).eoff };
                // SAFETY: `r + 1 <= br.nrows`.
                let cnt = unsafe { *eoff.add(r as usize + 1) - *eoff.add(r as usize) } as usize;
                total += nchild * cnt;
            }
        }
    }
    // SAFETY: `rr.elem[ncols]` holds the private ElemBlock pointer.
    let cur_blk_v = unsafe { *rr.elem.add(ncols) };
    let need_alloc = total > 0
        && (cur_blk_v.is_null() || {
            // SAFETY: `cur_blk_v` was allocated after `ElemBlockHeader`.
            let hdr = unsafe {
                &*(cur_blk_v
                    .cast::<u8>()
                    .sub(size_of::<ElemBlockHeader>())
                    .cast::<ElemBlockHeader>())
            };
            hdr.cap < total
        });
    if need_alloc {
        if !cur_blk_v.is_null() {
            // SAFETY: frees previous ElemBlock.
            unsafe {
                host_free(
                    cur_blk_v
                        .cast::<u8>()
                        .sub(size_of::<ElemBlockHeader>())
                        .cast(),
                )
            };
        }
        let cap = total.max(16);
        let bytes = size_of::<ElemBlockHeader>() + cap * size_of::<SiftColValueC>();
        // SAFETY: allocates ElemBlock in `br.mcxt`.
        let raw = unsafe { host_alloc(br.mcxt, bytes, 8, false) }.cast::<u8>();
        // SAFETY: writes header `cap` and stores pointer to value array in `rr.elem[ncols]`.
        unsafe {
            (*raw.cast::<ElemBlockHeader>()).cap = cap;
            *rr.elem.add(ncols) = raw
                .add(size_of::<ElemBlockHeader>())
                .cast::<SiftColValueC>();
        }
    }
    // SAFETY: `rr.elem[ncols]` holds ElemBlock value array pointer.
    let mut next = unsafe { *rr.elem.add(ncols) };
    // SAFETY: zeroes `rr.elem[0..ncols]`.
    unsafe { ptr::write_bytes(rr.elem, 0, ncols) };
    for (id, cdef) in cols.iter().enumerate() {
        if cdef.parent >= 0 {
            // SAFETY: `id < ncols`.
            unsafe {
                ptr::write_bytes(rr.val.add(id), 0, 1);
                (*rr.val.add(id)).isnull = true;
            }
            continue;
        }
        // SAFETY: `b` and `rr.val[id]` are valid.
        unsafe { sift_cbatch_value(b, id as c_int, r, rr.val.add(id)) };
        if cdef.kind != SIFT_COLK_GROUP {
            continue;
        }
        // SAFETY: `br.col[id].eoff` is valid.
        let eoff = unsafe { (*br.col.add(id)).eoff };
        // SAFETY: `r + 1 <= br.nrows`.
        let first = unsafe { *eoff.add(r as usize) };
        // SAFETY: `r + 1 <= br.nrows`.
        let count = unsafe { *eoff.add(r as usize + 1) } - first;
        for (c, ch) in cols.iter().enumerate().skip(id + 1) {
            if i32::from(ch.parent) == id as i32 {
                // SAFETY: `c < ncols`.
                unsafe { *rr.elem.add(c) = next };
                for j in 0..count {
                    // SAFETY: `next` is within allocated ElemBlock capacity.
                    unsafe {
                        sift_cbatch_value(b, c as c_int, first + j, next);
                        next = next.add(1);
                    }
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
    if row.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `row`.
    let rr = unsafe { &mut *row };
    if rr.val.is_null() {
        return;
    }
    let ncols = rr.ncols.max(0) as usize;
    // SAFETY: `rr.elem[ncols]` holds ElemBlock value pointer or null.
    let blk_v = unsafe { *rr.elem.add(ncols) };
    if !blk_v.is_null() {
        // SAFETY: frees ElemBlock starting at header.
        unsafe { host_free(blk_v.cast::<u8>().sub(size_of::<ElemBlockHeader>()).cast()) };
    }
    // SAFETY: frees `rr.elem` and `rr.val`.
    unsafe {
        host_free(rr.elem.cast());
        host_free(rr.val.cast());
        ptr::write_bytes(row, 0, 1);
    }
}

fn copy_slot_inner(
    dst: &mut SiftColBatchC,
    src: &SiftColBatchC,
    id: usize,
    slot: u32,
) -> Result<(), SiftError> {
    // SAFETY: `id < ncols`.
    let store = unsafe { (*(*dst.schema).cols.add(id)).store };
    if matches!(store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8) {
        // SAFETY: `id < ncols`.
        let sv = unsafe { &*src.col.add(id) };
        // SAFETY: `sv.ovf`/`sv.nulls` cover `slot` when non-null.
        let ovf = unsafe { bit_test(sv.ovf, slot) };
        // SAFETY: `sv.nulls` covers `slot` when non-null.
        let isnull = ovf || unsafe { bit_test(sv.nulls, slot) };
        let tag = if !sv.otag.is_null() {
            // SAFETY: `slot < sv.cap`.
            unsafe { *sv.otag.add(slot as usize) }
        } else {
            SIFT_COLTAG_UNKNOWN
        };
        // SAFETY: `slot < sv.n`.
        let key = unsafe { *sv.key.add(slot as usize) };
        let mcxt = dst.mcxt;
        // SAFETY: `id < ncols`.
        let dv = unsafe { &mut *dst.col.add(id) };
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
        // SAFETY: `src` is valid.
        unsafe { sift_cbatch_value(src, id as c_int, slot, &mut val) };
        put_value_inner(dst, id, &val)
    }
}

fn copy_str_rows(
    dst: &mut SiftColBatchC,
    rref: *const SiftColRowRefC,
    stride: usize,
    n: u32,
    id: usize,
) -> Result<(), SiftError> {
    use std::collections::HashMap;
    let mut maps: HashMap<usize, Vec<i64>> = HashMap::new();
    let mcxt = dst.mcxt;
    // SAFETY: `id < ncols`.
    vals_reserve_inner(mcxt, unsafe { &mut *dst.col.add(id) }, n);
    // SAFETY: `id < ncols`.
    let ddict = unsafe { *dst.dict.add(id) };
    let dict_bytes_lim = SIFT_COL_DICT_MAX_BYTES as u64;
    for i in 0..(n as usize) {
        // SAFETY: `rref + i * stride` is valid.
        let rr = unsafe { &*(rref.cast::<u8>().add(i * stride).cast::<SiftColRowRefC>()) };
        // SAFETY: `rr.b` is valid.
        let src = unsafe { &*rr.b };
        // SAFETY: `id < ncols`.
        let sv = unsafe { &*src.col.add(id) };
        let r = rr.row;
        // SAFETY: `sv.ovf`/`sv.nulls` cover `r`.
        let mut ovf = unsafe { bit_test(sv.ovf, r) };
        // SAFETY: `sv.nulls` covers `r`.
        let mut isnull = ovf || unsafe { bit_test(sv.nulls, r) };
        let mut tag = if !sv.otag.is_null() {
            // SAFETY: `r < sv.cap`.
            unsafe { *sv.otag.add(r as usize) }
        } else {
            SIFT_COLTAG_UNKNOWN
        };
        let mut key = 0i64;
        if !isnull {
            // SAFETY: `id < ncols`.
            let sdict = unsafe { *src.dict.add(id) };
            // SAFETY: `sdict` is valid.
            let sn = unsafe { (*sdict).n } as usize;
            let to = maps
                .entry(sdict as usize)
                .or_insert_with(|| vec![-1i64; sn.max(1)]);
            // SAFETY: `r < sv.n`.
            let skey = unsafe { *sv.key.add(r as usize) } as usize;
            key = to[skey];
            if key < 0 {
                let mut len = 0u32;
                // SAFETY: `sdict` and `skey` are valid.
                let s = unsafe { sift_cdict_str(sdict, skey as u32, &mut len) };
                if leaf_fits_inner(dst, id, s.cast::<u8>(), len) {
                    let code = intern_checked(ddict, s.cast::<u8>(), len)?;
                    key = i64::from(code);
                    to[skey] = key;
                }
            } else {
                // SAFETY: `id < ncols` and `ddict` is valid.
                let dlong = unsafe { (*dst.col.add(id)).str_long };
                // SAFETY: `ddict` is valid.
                let dnbytes = unsafe { (*ddict).nbytes as u64 };
                if dlong || dnbytes > dict_bytes_lim {
                    // SAFETY: `key` is a valid code in `ddict`.
                    let clen = unsafe { cdict_len(&*ddict, key as u32) };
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
                // SAFETY: `key` is a valid code in `ddict`.
                let clen = unsafe { cdict_len(&*ddict, key as u32) };
                str_record_inner(dst, id, clen);
            }
        }
        if isnull || ovf || tag != SIFT_COLTAG_UNKNOWN {
            // SAFETY: `id < ncols`.
            vals_put_inner(
                mcxt,
                unsafe { &mut *dst.col.add(id) },
                key,
                isnull,
                ovf,
                tag,
            );
        } else {
            // SAFETY: `id < ncols` and reserved above.
            let dv = unsafe { &mut *dst.col.add(id) };
            // SAFETY: `dv.n < dv.cap`.
            unsafe { *dv.key.add(dv.n as usize) = key };
            dv.n += 1;
        }
    }
    Ok(())
}

fn batch_copy_rows_inner(
    dst: &mut SiftColBatchC,
    rref: *const SiftColRowRefC,
    stride: usize,
    n: u32,
    scope_leaf: c_int,
    scope_key: i64,
    kept: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: `dst.schema` is valid.
    let sr = unsafe { &*dst.schema };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` has `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let base = dst.nrows;
    let mcxt = dst.mcxt;

    batch_reserve_rows_inner(dst, n);
    for i in 0..(n as usize) {
        // SAFETY: `rref + i * stride` is valid.
        let rr = unsafe { &*(rref.cast::<u8>().add(i * stride).cast::<SiftColRowRefC>()) };
        // SAFETY: `rr.b` and `rr.row` are valid; `base + i < dst.rowcap`.
        unsafe { *dst.keys.add((base as usize) + i) = *(*rr.b).keys.add(rr.row as usize) };
    }
    batch_check_keys_inner(dst, n, dst.keyed)?;

    for (id, cdef) in cols.iter().enumerate() {
        if cdef.parent >= 0 {
            continue;
        }
        // SAFETY: `kept` has `ncols` entries when non-null.
        let is_kept = kept.is_null() || unsafe { *kept.add(id) };
        if (id as c_int) == scope_leaf {
            // SAFETY: `id < ncols`.
            let dv = unsafe { &mut *dst.col.add(id) };
            vals_reserve_inner(mcxt, dv, n);
            for i in 0..(n as usize) {
                // SAFETY: `dv.n + i < dv.cap`.
                unsafe { *dv.key.add((dv.n as usize) + i) = scope_key };
            }
            dv.n += n;
        } else if !is_kept && cdef.kind != SIFT_COLK_GROUP && cdef.store != SIFT_COLS_VAR {
            // SAFETY: `id < ncols`.
            let dv = unsafe { &mut *dst.col.add(id) };
            vals_reserve_inner(mcxt, dv, n);
            // SAFETY: `dv.n + n <= dv.cap`.
            unsafe { ptr::write_bytes(dv.key.add(dv.n as usize), 0, n as usize) };
            bitmap_set_range(mcxt, &mut dv.nulls, dv.cap, dv.n, n);
            dv.n += n;
        } else if is_kept
            && cdef.kind != SIFT_COLK_GROUP
            && matches!(cdef.store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8)
        {
            // SAFETY: `id < ncols`.
            let dv = unsafe { &mut *dst.col.add(id) };
            vals_reserve_inner(mcxt, dv, n);
            for i in 0..(n as usize) {
                // SAFETY: `rref + i * stride` is valid.
                let rr = unsafe { &*(rref.cast::<u8>().add(i * stride).cast::<SiftColRowRefC>()) };
                // SAFETY: `rr.b` is valid and `id < ncols`.
                let sv = unsafe { &*(*rr.b).col.add(id) };
                let r = rr.row;
                let di = dv.n + (i as u32);
                // SAFETY: `di < dv.cap` and `r < sv.n`.
                unsafe { *dv.key.add(di as usize) = *sv.key.add(r as usize) };
                if sv.nulls.is_null() && sv.ovf.is_null() && sv.otag.is_null() {
                    continue;
                }
                // SAFETY: `sv.ovf`/`sv.nulls` cover `r`.
                let ovf = unsafe { bit_test(sv.ovf, r) };
                // SAFETY: `sv.nulls` covers `r`.
                if ovf || unsafe { bit_test(sv.nulls, r) } {
                    bitmap_set_inner(mcxt, &mut dv.nulls, dv.cap, di);
                }
                if ovf {
                    bitmap_set_inner(mcxt, &mut dv.ovf, dv.cap, di);
                }
                if !sv.otag.is_null() {
                    // SAFETY: `r < sv.cap`.
                    let t = unsafe { *sv.otag.add(r as usize) };
                    if t != SIFT_COLTAG_UNKNOWN {
                        if dv.otag.is_null() {
                            // SAFETY: allocates zeroed `dv.otag` in `mcxt`.
                            dv.otag =
                                unsafe { host_alloc(mcxt, dv.cap as usize, 1, true) }.cast::<u8>();
                        }
                        // SAFETY: `di < dv.cap`.
                        unsafe { *dv.otag.add(di as usize) = t };
                    }
                }
            }
            dv.n += n;
        } else if n > 1 && is_kept && cdef.store == SIFT_COLS_STR && cdef.kind != SIFT_COLK_GROUP {
            copy_str_rows(dst, rref, stride, n, id)?;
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
            for i in 0..(n as usize) {
                // SAFETY: `rref + i * stride` is valid.
                let rr = unsafe { &*(rref.cast::<u8>().add(i * stride).cast::<SiftColRowRefC>()) };
                // SAFETY: `rr.b` is valid.
                let src = unsafe { &*rr.b };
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
                // SAFETY: `src.col[id].eoff` is valid.
                let seoff = unsafe { (*src.col.add(id)).eoff };
                // SAFETY: `r + 1 <= src.nrows`.
                let first = unsafe { *seoff.add(r as usize) };
                let count = if !is_kept {
                    0
                } else {
                    // SAFETY: `r + 1 <= src.nrows`.
                    let next_off = unsafe { *seoff.add(r as usize + 1) };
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
    for i in 0..(n as usize) {
        // SAFETY: `rref + i * stride` is valid.
        let rr = unsafe { &*(rref.cast::<u8>().add(i * stride).cast::<SiftColRowRefC>()) };
        // SAFETY: `rr.b` is valid.
        let src = unsafe { &*rr.b };
        let xmin = if src.hasver {
            // SAFETY: `rr.row < src.nrows`.
            unsafe { *src.xmin.add(rr.row as usize) }
        } else {
            0
        };
        if dst.hasver || xmin != 0 {
            let cmin = if src.hasver {
                // SAFETY: `rr.row < src.nrows`.
                unsafe { *src.cmin.add(rr.row as usize) }
            } else {
                0
            };
            // SAFETY: `dst` is valid and `base + i < dst.rowcap`.
            unsafe { sift_cbatch_set_ver(dst, base + (i as u32), xmin, cmin) };
        }
    }
    dst.nrows = base + n;
    Ok(())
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
    ffi_guard!(err, {
        if dst.is_null() || rref.is_null() || n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `dst` and `rref`.
        batch_copy_rows_inner(
            unsafe { &mut *dst },
            rref,
            stride,
            n,
            scope_leaf,
            scope_key,
            kept,
        )
    })
}

fn batch_copy_run(
    dst: &mut SiftColBatchC,
    src: &SiftColBatchC,
    r: u32,
    len: u32,
) -> Result<(), SiftError> {
    let mcxt = dst.mcxt;
    batch_reserve_rows_inner(dst, len);
    for k in 0..len {
        // SAFETY: `r + k < src.nrows`.
        let key = unsafe { *src.keys.add((r + k) as usize) };
        let prev = if k > 0 {
            // SAFETY: `r + k - 1 < src.nrows`.
            unsafe { *src.keys.add((r + k - 1) as usize) }
        } else if dst.nrows > 0 {
            // SAFETY: `dst.nrows > 0`.
            unsafe { *dst.keys.add((dst.nrows - 1) as usize) }
        } else {
            0
        };
        batch_check_key_inner(dst, key, dst.nrows + k == 0, prev)?;
    }
    // SAFETY: `dst.keys` has room for `dst.nrows + len`; `src.keys` has `r + len`.
    unsafe {
        ptr::copy_nonoverlapping(
            src.keys.add(r as usize),
            dst.keys.add(dst.nrows as usize),
            len as usize,
        );
    }
    // SAFETY: `dst.schema` is valid.
    let ncols = unsafe { (*dst.schema).ncols }.max(0) as usize;
    for id in 0..ncols {
        // SAFETY: `id < ncols`.
        let sv = unsafe { &*src.col.add(id) };
        // SAFETY: `id < ncols`.
        let dv = unsafe { &mut *dst.col.add(id) };
        vals_reserve_inner(mcxt, dv, len);
        // SAFETY: `dv.key` and `sv.key` have matching ranges.
        unsafe {
            ptr::copy_nonoverlapping(
                sv.key.add(r as usize),
                dv.key.add(dv.n as usize),
                len as usize,
            );
        }
        for k in 0..len {
            // SAFETY: `sv.ovf`/`sv.nulls` cover `r + k`.
            let ovf = unsafe { bit_test(sv.ovf, r + k) };
            // SAFETY: `sv.nulls` covers `r + k`.
            if ovf || unsafe { bit_test(sv.nulls, r + k) } {
                bitmap_set_inner(mcxt, &mut dv.nulls, dv.cap, dv.n + k);
            }
            if ovf {
                bitmap_set_inner(mcxt, &mut dv.ovf, dv.cap, dv.n + k);
            }
            if !sv.otag.is_null() {
                // SAFETY: `r + k < sv.cap`.
                let t = unsafe { *sv.otag.add((r + k) as usize) };
                if t != SIFT_COLTAG_UNKNOWN {
                    if dv.otag.is_null() {
                        // SAFETY: allocates zeroed `dv.otag` in `mcxt`.
                        dv.otag =
                            unsafe { host_alloc(mcxt, dv.cap as usize, 1, true) }.cast::<u8>();
                    }
                    // SAFETY: `dv.n + k < dv.cap`.
                    unsafe { *dv.otag.add((dv.n + k) as usize) = t };
                }
            }
        }
        dv.n += len;
    }
    for k in 0..len {
        let xmin = if src.hasver {
            // SAFETY: `r + k < src.nrows`.
            unsafe { *src.xmin.add((r + k) as usize) }
        } else {
            0
        };
        if dst.hasver || xmin != 0 {
            let cmin = if src.hasver {
                // SAFETY: `r + k < src.nrows`.
                unsafe { *src.cmin.add((r + k) as usize) }
            } else {
                0
            };
            // SAFETY: `dst` is valid and `dst.nrows + k < dst.rowcap`.
            unsafe { sift_cbatch_set_ver(dst, dst.nrows + k, xmin, cmin) };
        }
    }
    dst.nrows += len;
    Ok(())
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
    ffi_guard!(err, {
        if dst.is_null() || src.is_null() || nsrc <= 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `dst` and `src[0..nsrc]`.
        let dr = unsafe { &mut *dst };
        let ns = nsrc as usize;
        // SAFETY: `src` holds `ns` valid pointers.
        let srcs = unsafe { slice::from_raw_parts(src, ns) };
        // SAFETY: `dr.schema` is valid.
        let sr = unsafe { &*dr.schema };
        let ncols = sr.ncols.max(0) as usize;
        // SAFETY: `sr.cols` has `ncols` entries.
        let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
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
                // SAFETY: `srcs[i]` is valid.
                let sb = unsafe { &*srcs[i] };
                if pos[i] < sb.nrows {
                    // SAFETY: `pos[i] < sb.nrows`.
                    let k = unsafe { *sb.keys.add(pos[i] as usize) };
                    if first.is_none() || k < min {
                        first = Some(i);
                        min = k;
                    }
                }
            }
            let Some(fi) = first else {
                break;
            };
            // SAFETY: `srcs[fi]` is valid.
            let fb = unsafe { &*srcs[fi] };
            if runs {
                let mut len = 1u32;
                for i in 0..ns {
                    if i != fi {
                        // SAFETY: `srcs[i]` is valid.
                        let sb = unsafe { &*srcs[i] };
                        if pos[i] < sb.nrows {
                            // SAFETY: `pos[i] < sb.nrows`.
                            let k = unsafe { *sb.keys.add(pos[i] as usize) };
                            next = next.min(k);
                        }
                    }
                }
                while pos[fi] + len < fb.nrows
                    // SAFETY: `pos[fi] + len < fb.nrows`.
                    && unsafe { *fb.keys.add((pos[fi] + len) as usize) } < next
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
            batch_copy_rows_inner(
                dr,
                &rref,
                size_of::<SiftColRowRefC>(),
                1,
                -1,
                0,
                ptr::null(),
            )?;
            for i in 0..ns {
                // SAFETY: `srcs[i]` is valid.
                let sb = unsafe { &*srcs[i] };
                if pos[i] < sb.nrows
                    // SAFETY: `pos[i] < sb.nrows`.
                    && unsafe { *sb.keys.add(pos[i] as usize) } == min
                {
                    pos[i] += 1;
                }
            }
        }
        Ok(())
    })
}
