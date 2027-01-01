use crate::core::batch::{
    BitmapField, SiftColRowC, SiftColRowRefC, batch_check_key_inner, batch_check_keys_inner, batch_group_end_inner,
    batch_reserve_rows_inner, batch_row_begin_inner, bitmap_set_inner, bitmap_set_range, intern_checked,
    leaf_fits_inner, put_value_inner, sift_cbatch_set_ver, str_record_inner, tid_to_key, vals_put_inner,
    vals_reserve_inner,
};
use crate::core::{SiftColBatchC, bit_test};
use crate::table::col::dict::{SiftColValueC, cdict_len};
use crate::table::col::dict_order::sift_cdict_str;
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN,
    SIFT_COLTAG_UNSURE,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::f8_from_key;
use sift_col_api::format::SIFT_COL_DICT_MAX_BYTES;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub unsafe extern "C" fn sift_rs_cfound_put(
    view: *mut SiftColBatchC,
    leaf: c_int,
    v: *const SiftColValueC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if view.is_null() || v.is_null() || leaf < 0 {
                return Ok(());
            }
            put_value_inner(&mut *view, leaf as usize, &*v)
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_cbatch_kinds_exact(batch: Option<&SiftColBatchC>) -> bool {
    unsafe {
        let Some(br) = batch else {
            return true;
        };
        let ncols = (*br.schema).ncols();
        for cv in opt_slice(br.col, ncols) {
            if !cv.otag.is_null() && cv.n > 0 {
                let tags = crate::guard::opt_slice(cv.otag, cv.n as usize);
                if tags.contains(&SIFT_COLTAG_UNSURE) {
                    return false;
                }
            }
        }
        true
    }
}
/// # Safety
/// `row` has a value for each leaf of `batch`, with the elements of its arrays and the bytes that they point to.
pub(crate) unsafe fn batch_add_row(
    batch: &mut SiftColBatchC,
    row: &SiftColRowC,
    [xmin, cmin]: [u32; 2],
) -> Result<(), SiftError> {
    batch_row_begin_inner(batch, tid_to_key(row.tid))?;
    // SAFETY: as promised, and the batch holds its schema.
    unsafe {
        let cols = (*batch.schema).cols();
        let ncols = cols.len();
        let values = opt_slice(row.val, ncols);
        for (id, (col, v)) in cols.iter().zip(values).enumerate() {
            if col.parent >= 0 {
                continue;
            }
            put_value_inner(batch, id, v)?;
            if col.kind != SIFT_COLK_GROUP {
                continue;
            }
            let count = if !v.isnull && !v.overflow {
                let cnt = v.v as i64;
                if cnt < 0 || cnt > i64::from(i32::MAX) {
                    return Err(SiftError::invalid(format!("sift_col: array of {cnt} elements")));
                }
                cnt as u32
            } else {
                0
            };
            batch_group_end_inner(batch, id, count);
            let elem_ptrs = opt_slice(row.elem, ncols);
            for (c, cdef) in cols.iter().enumerate().skip(id + 1) {
                if i32::from(cdef.parent) == (id as i32) {
                    for elem in opt_slice(elem_ptrs[c], count as usize) {
                        put_value_inner(batch, c, elem)?;
                    }
                }
            }
        }
        if batch.hasver || xmin != 0 {
            sift_cbatch_set_ver(batch, batch.nrows, xmin, cmin);
        }
    }
    batch.nrows += 1;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_cbatch_add_ver(
    b: *mut SiftColBatchC,
    row: *const SiftColRowC,
    xmin: u32,
    cmin: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller passes a batch and a row of its schema, or null.
    unsafe {
        crate::guard::run_ffi(err, || match (b.as_mut(), row.as_ref()) {
            (Some(batch), Some(row)) => batch_add_row(batch, row, [xmin, cmin]),
            _ => Ok(()),
        })
    }
}
pub unsafe extern "C" fn sift_cbatch_value(b: *const SiftColBatchC, col: c_int, slot: u32, v: *mut SiftColValueC) {
    unsafe {
        if b.is_null() || v.is_null() || col < 0 {
            return;
        }
        sift_pg_base::zero::zero_slice(v, 1);
        let br = &*b;
        let ci = col as usize;
        let si = slot as usize;
        let vals = &opt_slice(br.col, ci + 1)[ci];
        let (key, vr) = (opt_slice(vals.key, si + 1)[si], &mut *v);
        vr.isnull = bit_test(vals.nulls, slot);
        vr.overflow = bit_test(vals.ovf, slot);
        vr.tag = if !vals.otag.is_null() { opt_slice(vals.otag, si + 1)[si] } else { SIFT_COLTAG_UNKNOWN };
        if vr.isnull {
            return;
        }
        let store = opt_slice((*br.schema).cols_ptr(), ci + 1)[ci].store;
        match store {
            SIFT_COLS_INT => vr.v = key as usize,
            SIFT_COLS_STR => {
                let d = &*opt_slice(br.dict, ci + 1)[ci];
                let off = opt_slice(d.off, key as usize + 1)[key as usize] as usize;
                vr.v = d.bytes.add(off) as usize;
                vr.len = cdict_len(d, key as u32);
            }
            SIFT_COLS_VAR => {
                let off = opt_slice(vals.voff, si + 1)[si] as usize;
                vr.v = vals.vb.add(off) as usize;
                vr.len = key as u32;
            }
            _ => vr.v = f8_from_key(key).to_bits() as usize,
        }
    }
}
fn copy_slot_inner(dst: &mut SiftColBatchC, src: &SiftColBatchC, id: usize, slot: u32) -> Result<(), SiftError> {
    unsafe {
        let store = opt_slice((*dst.schema).cols_ptr(), id + 1)[id].store;
        if matches!(store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8) {
            let si = slot as usize;
            let sv = &opt_slice(src.col, id + 1)[id];
            let ovf = bit_test(sv.ovf, slot);
            let isnull = ovf || bit_test(sv.nulls, slot);
            let tag = if !sv.otag.is_null() { opt_slice(sv.otag, si + 1)[si] } else { SIFT_COLTAG_UNKNOWN };
            let key = opt_slice(sv.key, si + 1)[si];
            let mcxt = dst.mcxt.as_ref();
            let dv = &mut opt_slice_mut(dst.col, id + 1)[id];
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
            sift_cbatch_value(src, id as i32, slot, &mut val);
            put_value_inner(dst, id, &val)
        }
    }
}
fn copy_str_rows(
    dst: &mut SiftColBatchC,
    rows: impl ExactSizeIterator<Item = SiftColRowRefC>,
    id: usize,
) -> Result<(), SiftError> {
    unsafe {
        use std::collections::HashMap;
        let n = rows.len() as u32;
        let mut maps: HashMap<usize, Vec<i64>> = HashMap::new();
        let mcxt = dst.mcxt.as_ref();
        vals_reserve_inner(mcxt, &mut opt_slice_mut(dst.col, id + 1)[id], n);
        let ddict = opt_slice(dst.dict, id + 1)[id];
        let dict_bytes_lim = SIFT_COL_DICT_MAX_BYTES as u64;
        for rr in rows {
            let src = &*rr.b;
            let sv = &opt_slice(src.col, id + 1)[id];
            let r = rr.row;
            let ri = r as usize;
            let mut ovf = bit_test(sv.ovf, r);
            let mut isnull = ovf || bit_test(sv.nulls, r);
            let mut tag = if !sv.otag.is_null() { opt_slice(sv.otag, ri + 1)[ri] } else { SIFT_COLTAG_UNKNOWN };
            let mut key = 0i64;
            if !isnull {
                let sdict = opt_slice(src.dict, id + 1)[id];
                let sn = (*sdict).n as usize;
                let to = maps.entry(sdict as usize).or_insert_with(|| vec![-1i64; sn.max(1)]);
                let skey = opt_slice(sv.key, ri + 1)[ri] as usize;
                key = to[skey];
                if key < 0 {
                    let mut len = 0u32;
                    let s = sift_cdict_str(sdict, skey as u32, &mut len);
                    let s_bytes = opt_slice(s.cast::<u8>(), len as usize);
                    if leaf_fits_inner(dst, id, Some(s_bytes), len) {
                        let code = intern_checked(&mut *ddict, s_bytes)?;
                        key = i64::from(code);
                        to[skey] = key;
                    }
                } else {
                    let (dlong, dnbytes) = (opt_slice(dst.col, id + 1)[id].str_long, (*ddict).nbytes as u64);
                    if dlong || dnbytes > dict_bytes_lim {
                        let clen = cdict_len(&*ddict, key as u32);
                        if !leaf_fits_inner(dst, id, None, clen) {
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
            let dv = &mut opt_slice_mut(dst.col, id + 1)[id];
            if isnull || ovf || tag != SIFT_COLTAG_UNKNOWN {
                vals_put_inner(mcxt, dv, key, isnull, ovf, tag);
            } else {
                let dn = dv.n as usize;
                opt_slice_mut(dv.key, dv.cap as usize)[dn] = key;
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
    unsafe {
        let sr = &*dst.schema;
        let ncols = sr.ncols();
        let cols = sr.cols();
        let n = rows.len() as u32;
        let (base, mcxt) = (dst.nrows, dst.mcxt.as_ref());
        batch_reserve_rows_inner(dst, n);
        let dst_keys = opt_slice_mut(dst.keys, (base + n) as usize);
        for (i, rr) in rows.clone().enumerate() {
            let src = &*rr.b;
            dst_keys[(base as usize) + i] = opt_slice(src.keys, src.nrows as usize)[rr.row as usize];
        }
        batch_check_keys_inner(dst, n, dst.keyed)?;
        let mut keep = kept.unwrap_or_default().iter();
        for (id, cdef) in cols.iter().enumerate() {
            let is_kept = keep.next().copied().unwrap_or(true);
            if cdef.parent >= 0 {
                continue;
            }
            let scoped = id as i32 == scope_leaf;
            if scoped || (!is_kept && cdef.kind != SIFT_COLK_GROUP && cdef.store != SIFT_COLS_VAR) {
                let dv = &mut opt_slice_mut(dst.col, ncols)[id];
                vals_reserve_inner(mcxt, dv, n);
                let keys = opt_slice_mut(dv.key.add(dv.n as usize).cast::<MaybeUninit<i64>>(), rows.len());
                keys.fill(MaybeUninit::new(if scoped { scope_key } else { 0 }));
                if !scoped {
                    bitmap_set_range(mcxt, dv, BitmapField::Nulls, dv.n, n);
                }
                dv.n += n;
            } else if is_kept
                && cdef.kind != SIFT_COLK_GROUP
                && matches!(cdef.store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8)
            {
                let dv = &mut opt_slice_mut(dst.col, ncols)[id];
                vals_reserve_inner(mcxt, dv, n);
                let dkeys = opt_slice_mut(dv.key, dv.cap as usize);
                for (i, rr) in rows.clone().enumerate() {
                    let src = &*rr.b;
                    let sv = &opt_slice(src.col, ncols)[id];
                    let (r, di) = (rr.row, dv.n + (i as u32));
                    let ri = r as usize;
                    dkeys[di as usize] = opt_slice(sv.key, ri + 1)[ri];
                    if sv.nulls.is_null() && sv.ovf.is_null() && sv.otag.is_null() {
                        continue;
                    }
                    let ovf = bit_test(sv.ovf, r);
                    if ovf || bit_test(sv.nulls, r) {
                        bitmap_set_inner(mcxt, dv, BitmapField::Nulls, di);
                    }
                    if ovf {
                        bitmap_set_inner(mcxt, dv, BitmapField::Ovf, di);
                    }
                    if !sv.otag.is_null() {
                        let t = opt_slice(sv.otag, ri + 1)[ri];
                        if t != SIFT_COLTAG_UNKNOWN {
                            if dv.otag.is_null() {
                                dv.otag = host_alloc(dst.mcxt, dv.cap as usize, 1, true).cast::<u8>();
                            }
                            opt_slice_mut(dv.otag, dv.cap as usize)[di as usize] = t;
                        }
                    }
                }
                dv.n += n;
            } else if n > 1 && is_kept && cdef.store == SIFT_COLS_STR && cdef.kind != SIFT_COLK_GROUP {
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
                    let (src, r) = (&*rr.b, rr.row);
                    dst.nrows = base + (i as u32);
                    if !is_kept {
                        put_value_inner(dst, id, &null_val)?;
                    } else {
                        copy_slot_inner(dst, src, id, r)?;
                    }
                    if cdef.kind != SIFT_COLK_GROUP {
                        continue;
                    }
                    let seoff = opt_slice(opt_slice(src.col, ncols)[id].eoff, r as usize + 2);
                    let first = seoff[r as usize];
                    let count = if !is_kept { 0 } else { seoff[r as usize + 1] - first };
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
            let ri = rr.row as usize;
            let xmin = if src.hasver { opt_slice(src.xmin, src.nrows as usize)[ri] } else { 0 };
            if dst.hasver || xmin != 0 {
                let cmin = if src.hasver { opt_slice(src.cmin, src.nrows as usize)[ri] } else { 0 };
                sift_cbatch_set_ver(dst, base + (i as u32), xmin, cmin);
            }
        }
        dst.nrows = base + n;
        Ok(())
    }
}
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
    unsafe {
        let _f = || {
            if dst.is_null() || rref.is_null() || n == 0 {
                return Ok(());
            }
            let rows = (0..n as usize).map(|i| *rref.byte_add(i * stride));
            let dst = &mut *dst;
            let kept = (!kept.is_null()).then(|| opt_slice(kept, (*dst.schema).ncols()));
            batch_copy_rows_inner(dst, rows, scope_leaf, scope_key, kept)
        };
        crate::guard::run_ffi(err, _f)
    }
}
fn batch_copy_run(dst: &mut SiftColBatchC, src: &SiftColBatchC, r: u32, len: u32) -> Result<(), SiftError> {
    unsafe {
        let mcxt = dst.mcxt.as_ref();
        batch_reserve_rows_inner(dst, len);
        let keys = crate::guard::opt_slice(src.keys.add(r as usize), len as usize);
        let mut prev = opt_slice(dst.keys, dst.nrows as usize).last().copied();
        for &key in keys {
            batch_check_key_inner(dst, key, prev.is_none(), prev.unwrap_or_default())?;
            prev = Some(key);
        }
        sift_pg_base::guard::write_slice(dst.keys.add(dst.nrows as usize), keys);
        let ncols = (*dst.schema).ncols();
        let (source, target) = (opt_slice(src.col, ncols), opt_slice_mut(dst.col, ncols));
        for (sv, dv) in source.iter().zip(target) {
            vals_reserve_inner(mcxt, dv, len);
            let values = crate::guard::opt_slice(sv.key.add(r as usize), len as usize);
            sift_pg_base::guard::write_slice(dv.key.add(dv.n as usize), values);
            let sv_otag = opt_slice(sv.otag, (r + len) as usize);
            for k in 0..len {
                let ovf = bit_test(sv.ovf, r + k);
                if ovf || bit_test(sv.nulls, r + k) {
                    bitmap_set_inner(mcxt, dv, BitmapField::Nulls, dv.n + k);
                }
                if ovf {
                    bitmap_set_inner(mcxt, dv, BitmapField::Ovf, dv.n + k);
                }
                if !sv_otag.is_empty() {
                    let t = sv_otag[(r + k) as usize];
                    if t != SIFT_COLTAG_UNKNOWN {
                        if dv.otag.is_null() {
                            dv.otag = host_alloc(dst.mcxt, dv.cap as usize, 1, true).cast::<u8>();
                        }
                        opt_slice_mut(dv.otag, dv.cap as usize)[(dv.n + k) as usize] = t;
                    }
                }
            }
            dv.n += len;
        }
        let sxmin = if src.hasver { opt_slice(src.xmin, (r + len) as usize) } else { &[] };
        let scmin = if src.hasver { opt_slice(src.cmin, (r + len) as usize) } else { &[] };
        for k in 0..len {
            let idx = (r + k) as usize;
            let xmin = sxmin.get(idx).copied().unwrap_or(0);
            if dst.hasver || xmin != 0 {
                let cmin = scmin.get(idx).copied().unwrap_or(0);
                sift_cbatch_set_ver(dst, dst.nrows + k, xmin, cmin);
            }
        }
        dst.nrows += len;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_cbatch_merge(
    dst: *mut SiftColBatchC,
    src: *const *mut SiftColBatchC,
    nsrc: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if dst.is_null() || src.is_null() || nsrc <= 0 {
                return Ok(());
            }
            let dr = &mut *dst;
            let ns = nsrc as usize;
            let (srcs, sr) = (crate::guard::opt_slice(src, ns), &*dr.schema);
            let cols = sr.cols();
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
                        let k = opt_slice(sb.keys, sb.nrows as usize)[pos[i] as usize];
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
                                next = next.min(opt_slice(sb.keys, sb.nrows as usize)[pos[i] as usize]);
                            }
                        }
                    }
                    let fb_keys = opt_slice(fb.keys, fb.nrows as usize);
                    while pos[fi] + len < fb.nrows && fb_keys[(pos[fi] + len) as usize] < next {
                        len += 1;
                    }
                    if len > 1 && min < next {
                        batch_copy_run(dr, fb, pos[fi], len)?;
                        pos[fi] += len;
                        continue;
                    }
                }
                let rref = SiftColRowRefC { b: srcs[fi], row: pos[fi] };
                batch_copy_rows_inner(dr, core::iter::once(rref), -1, 0, None)?;
                for i in 0..ns {
                    let sb = &*srcs[i];
                    if pos[i] < sb.nrows && opt_slice(sb.keys, sb.nrows as usize)[pos[i] as usize] == min {
                        pos[i] += 1;
                    }
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
