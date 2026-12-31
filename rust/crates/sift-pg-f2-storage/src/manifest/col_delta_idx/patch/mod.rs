pub mod exports;
use super::super::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use super::super::{corrupt_index_err, sift_r3_current_mcxt, try_alloc};
use super::*;
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KEY_ABSENT,
    SIFT_CELL_F8, SIFT_CELL_INT, col_kind, pack_col_flags,
};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
/* ---- view patching ---- */
unsafe fn copy_buf<T>(src: *const T, n: usize, cx: *mut HostMemCtx) -> Result<*mut T, SiftError> {
    unsafe {
        let bytes = n.max(1) * size_of::<T>();
        let dst = try_alloc(cx, bytes, false, false)?;
        if n > 0 {
            sift_pg_base::guard::copy_opt(src.cast::<u8>(), dst, n * size_of::<T>());
        }
        Ok(dst.cast())
    }
}
unsafe fn dict_code(d: &CSiftGranuleDict, s: *const u8, len: u32) -> u32 {
    unsafe {
        if d.n == 0 {
            return 0;
        }
        let offs = sift_pg_base::guard::opt_slice(d.off, (d.n as usize) + 1);
        let lo = sift_host::sort::partition_point_usize(0, d.n as usize, |mid| {
            let (o0, o1) = (offs[mid], offs[mid + 1]);
            sift_f2_str_cmp(d.bytes.add(o0 as usize), o1 - o0, s.cast(), len) < 0
        });
        if lo < d.n as usize {
            let (o0, o1) = (offs[lo], offs[lo + 1]);
            if sift_f2_str_cmp(d.bytes.add(o0 as usize), o1 - o0, s.cast(), len) == 0 {
                return lo as u32;
            }
        }
        d.n
    }
}
unsafe fn dict_to_strings(v: &mut CColView, n: usize, cx: *mut HostMemCtx) -> Result<(), SiftError> {
    unsafe {
        let s: *mut *const u8 = try_alloc(cx, n.max(1) * size_of::<*const u8>(), true, false)?.cast();
        let slen: *mut u32 = try_alloc(cx, n.max(1) * size_of::<u32>(), true, false)?.cast();
        let dict = &*v.dict;
        let isnull = sift_pg_base::guard::opt_slice(v.isnull, n);
        let dcode = sift_pg_base::guard::opt_slice(v.dcode, n);
        let offs = sift_pg_base::guard::opt_slice(dict.off, (dict.n as usize) + 1);
        let dst_s = sift_pg_base::guard::opt_slice_mut(s, n);
        let dst_slen = sift_pg_base::guard::opt_slice_mut(slen, n);
        for r in 0..n {
            if !isnull[r] {
                let code = dcode[r] as usize;
                let (o0, o1) = (offs[code], offs[code + 1]);
                dst_s[r] = dict.bytes.add(o0 as usize).cast();
                dst_slen[r] = o1 - o0;
            }
        }
        v.s = s.cast();
        v.slen = slen;
        v.dcode = ptr::null();
        v.dict = ptr::null();
    }
    Ok(())
}
/// Sets value `at` of an array of `n` values.
unsafe fn set<T>(array: *const T, n: usize, at: usize, value: T) {
    unsafe { sift_pg_base::guard::opt_slice_mut(array.cast_mut(), n)[at] = value };
}
unsafe fn put_cell(v: &mut CColView, p: &CSiftColDeltaPatch, n: usize, cx: *mut HostMemCtx) -> Result<(), SiftError> {
    unsafe {
        let r = p.row_ordinal as usize;
        let isnull = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
        if !v.keyp.is_null() {
            set(v.keyp, n, r, (p.flags & SIFT_CDCOL_KEY_ABSENT) == 0);
        }
        if v.isnull.is_null() {
            return Ok(());
        }
        let pkind = col_kind(p.flags);
        if pkind != v.kind {
            return Err(corrupt_index_err(format!(
                "corrupt column delta: a patch of leaf {} holds cell kind {}, the leaf holds {}",
                p.attnum, pkind, v.kind
            )));
        }
        set(v.isnull, n, r, isnull);
        set(v.tag, n, r, if (p.flags & SIFT_CDCOL_HAS_TAG) != 0 { p.tag } else { 0 });
        if v.kind == SIFT_CELL_INT {
            set(v.i, n, r, if isnull { 0 } else { p.val_bits as i64 });
        } else if v.kind == SIFT_CELL_F8 {
            set(v.f, n, r, if isnull { 0.0 } else { f64::from_bits(p.val_bits) });
        } else {
            if !v.dcode.is_null() {
                let dict = &*v.dict;
                let code =
                    if isnull { 0 } else { dict_code(dict, p.val_bits as usize as *const u8, u32::from(p.vlen)) };
                if code < dict.n {
                    set(v.dcode, n, r, code);
                    return Ok(());
                }
                dict_to_strings(v, n, cx)?;
            }
            set(v.s, n, r, if isnull { ptr::null() } else { p.val_bits as usize as *const core::ffi::c_char });
            set(v.slen, n, r, if isnull { 0 } else { u32::from(p.vlen) });
        }
        Ok(())
    }
}
#[inline]
fn patch_check(p: &CSiftColDeltaPatch, n: c_int) -> Result<(), SiftError> {
    if c_int::from(p.row_ordinal) >= n || p.attnum < SIFT_CD_ATT_TID_REMAP {
        return Err(corrupt_index_err(format!(
            "corrupt column delta: a patch names row {} of a granule of {} rows, column {}",
            p.row_ordinal, n, p.attnum
        )));
    }
    Ok(())
}
unsafe fn remap_tids_inner(gm: *const CSiftColDeltaGranMap, tids: *mut u64, n: c_int) -> Result<(), SiftError> {
    unsafe {
        if tids.is_null() {
            return Ok(());
        }
        let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
        sift_col_delta_patches_of(&mut it, gm, SIFT_CD_ATT_TID_REMAP);
        loop {
            let p = patch_next(&mut it);
            if p.is_null() {
                break;
            }
            let pr = &*p;
            patch_check(pr, n)?;
            *tids.add(pr.row_ordinal as usize) = pr.val_bits;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { remap_tids_inner(gm, tids, n) }
}
unsafe fn resize_elem_arr_inner(
    src: *const u8,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let new_total = (total - old_cnt + new_cnt) as usize;
        let dst = try_alloc(cx, new_total.max(1) * esz, src.is_null(), false)?;
        if !src.is_null() {
            let (head, gap) = (off as usize * esz, new_cnt as usize * esz);
            let tail = (total - off - old_cnt) as usize * esz;
            sift_pg_base::guard::copy_opt(src, dst, head);
            sift_pg_base::guard::opt_slice_mut(dst.add(head), gap).fill(0);
            sift_pg_base::guard::copy_opt(src.add(head + old_cnt as usize * esz), dst.add(head + gap), tail);
        }
        Ok(dst)
    }
}

pub unsafe fn sift_rs_cdi_resize_elem_arr(
    src: *const u8,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    let dst = unsafe { resize_elem_arr_inner(src, esz, off, old_cnt, new_cnt, total, cx)? };
    *out = dst.cast();
    Ok(())
}
unsafe fn resize_view_field<T>(
    slot: &mut *const T,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    if !slot.is_null() {
        *slot =
            unsafe { resize_elem_arr_inner((*slot).cast(), size_of::<T>(), off, old_cnt, new_cnt, total, cx)?.cast() };
    }
    Ok(())
}
/// Copies the arrays of a view of `total` values, with `new_cnt` null values in place of the `old_cnt` ones at `off`.
unsafe fn copy_view_resize(
    v: &mut CColView,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        resize_view_field(&mut v.keyp, off, old_cnt, new_cnt, total, cx)?;
        if v.isnull.is_null() {
            return Ok(());
        }
        resize_view_field(&mut v.isnull, off, old_cnt, new_cnt, total, cx)?;
        sift_pg_base::guard::opt_slice_mut(v.isnull.cast_mut().add(off as usize), new_cnt as usize).fill(true);
        v.tag = resize_elem_arr_inner(v.tag, 1, off, old_cnt, new_cnt, total, cx)?;
        if v.kind == SIFT_CELL_INT {
            resize_view_field(&mut v.i, off, old_cnt, new_cnt, total, cx)?;
        } else if v.kind == SIFT_CELL_F8 {
            resize_view_field(&mut v.f, off, old_cnt, new_cnt, total, cx)?;
        } else if !v.dcode.is_null() {
            resize_view_field(&mut v.dcode, off, old_cnt, new_cnt, total, cx)?;
        } else {
            resize_view_field(&mut v.s, off, old_cnt, new_cnt, total, cx)?;
            resize_view_field(&mut v.slen, off, old_cnt, new_cnt, total, cx)?;
        }
        resize_view_field(&mut v.xpay, off, old_cnt, new_cnt, total, cx)?;
        resize_view_field(&mut v.xplen, off, old_cnt, new_cnt, total, cx)
    }
}

unsafe fn patch_group_views(
    patch: &CSiftColDeltaPatch,
    ncols: c_int,
    parent: *const i16,
    views: *mut CColView,
    orig_views: *const CColView,
    copied: &mut [bool],
    n: c_int,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let (mut elem_off, mut elem_total) = (0u32, 0u32);
        let payload = group_payload(patch);
        walk_group(payload, |leaf_idx, kind, is_elem, elem_idx, count, cell_opt| {
            if c_int::from(leaf_idx) >= ncols {
                return Ok(());
            }
            let li = leaf_idx as usize;
            let v = &mut *views.add(li);
            if v.isnull.is_null() && v.keyp.is_null() {
                return Ok(());
            }
            let (idx, view_n) = if is_elem {
                if parent.is_null() {
                    return Ok(());
                }
                let pcol = *parent.add(li);
                if pcol < 0 || c_int::from(pcol) >= ncols {
                    return Ok(());
                }
                let pv = &*orig_views.add(pcol as usize);
                if pv.isnull.is_null() || pv.i.is_null() {
                    return Ok(());
                }
                if elem_idx == 0 {
                    let (mut off, mut old_cnt, mut total) = (0u32, 0u32, 0u32);
                    let target_r = usize::from(patch.row_ordinal);
                    for i in 0..n as usize {
                        let c = if *pv.isnull.add(i) { 0 } else { *pv.i.add(i) as u32 };
                        if i < target_r {
                            off += c;
                        } else if i == target_r {
                            old_cnt = c;
                        }
                        total += c;
                    }
                    elem_off = off;
                    elem_total = total - old_cnt + count;
                    if count != old_cnt || !copied[li] {
                        copy_view_resize(v, off, old_cnt, count, total, cx)?;
                        copied[li] = true;
                    }
                }
                if count == 0 {
                    return Ok(());
                }
                ((elem_off + elem_idx) as usize, elem_total as usize)
            } else {
                if elem_idx != 0 {
                    return Ok(());
                }
                if !copied[li] {
                    copy_view_resize(v, 0, 0, 0, n as u32, cx)?;
                    copied[li] = true;
                }
                (usize::from(patch.row_ordinal), n as usize)
            };
            let Some(cell) = cell_opt else {
                return Err(SiftError::invalid("non-empty group element must carry cell"));
            };
            let sp = CSiftColDeltaPatch {
                row_ordinal: idx as u16,
                attnum: (leaf_idx + 1) as i16,
                flags: pack_col_flags(cell.isnull, kind) | if cell.tag != 0 { SIFT_CDCOL_HAS_TAG } else { 0 },
                tag: cell.tag,
                vlen: cell.slen as u16,
                val_bits: if kind == SIFT_CELL_INT {
                    cell.i as u64
                } else if kind == SIFT_CELL_F8 {
                    cell.f.to_bits()
                } else {
                    cell.s as usize as u64
                },
            };
            put_cell(v, &sp, view_n, cx)?;
            if !cell.xp.is_null() {
                if v.xpay.is_null() {
                    v.xpay = try_alloc(cx, view_n.max(1) * size_of::<*const u8>(), true, false)?.cast();
                    v.xplen = try_alloc(cx, view_n.max(1) * size_of::<u32>(), true, false)?.cast();
                }
                set(v.xpay, view_n, idx, cell.xp);
                set(v.xplen, view_n, idx, cell.xplen);
            } else if !v.xpay.is_null() {
                set(v.xpay, view_n, idx, ptr::null());
                set(v.xplen, view_n, idx, 0);
            }
            Ok(())
        })
    }
}
