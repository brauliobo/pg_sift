pub(crate) mod exports;

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::manifest::col_delta_types::{
    CSiftCell, CSiftColDeltaPatch, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG,
    SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KEY_ABSENT, SIFT_CELL_F8, SIFT_CELL_INT, col_kind,
    pack_col_flags,
};
use crate::ffi_guard;

use super::super::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use super::super::{corrupt_index_err, r3_alloc, sift_r3_current_mcxt};
use super::*;

/* ---- view patching ---- */

unsafe fn copy_buf<T>(src: *const T, n: usize, cx: *mut HostMemCtx) -> Result<*mut T, SiftError> {
    let bytes = n.max(1) * size_of::<T>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dst = unsafe { r3_alloc(cx, bytes, false, false)? };
    if n > 0 {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), dst, n * size_of::<T>()) };
    }
    Ok(dst.cast())
}

unsafe fn copy_view(v: &mut CColView, n: usize, cx: *mut HostMemCtx) -> Result<(), SiftError> {
    // SAFETY: clones all non-null column arrays of length `n` into `cx`.
    unsafe {
        if !v.keyp.is_null() {
            v.keyp = copy_buf(v.keyp, n, cx)?;
        }
        if !v.isnull.is_null() {
            v.isnull = copy_buf(v.isnull, n, cx)?;
            v.tag = if !v.tag.is_null() {
                copy_buf(v.tag, n, cx)?
            } else {
                r3_alloc(cx, n.max(1), true, false)?
            };
            if v.kind == SIFT_CELL_INT {
                v.i = copy_buf(v.i, n, cx)?;
            } else if v.kind == SIFT_CELL_F8 {
                v.f = copy_buf(v.f, n, cx)?;
            } else if !v.dcode.is_null() {
                v.dcode = copy_buf(v.dcode, n, cx)?;
            } else {
                v.s = copy_buf(v.s, n, cx)?;
                v.slen = copy_buf(v.slen, n, cx)?;
            }
            if !v.xpay.is_null() {
                v.xpay = copy_buf(v.xpay, n, cx)?;
                v.xplen = copy_buf(v.xplen, n, cx)?;
            }
        }
    }
    Ok(())
}

unsafe fn dict_code(d: &CSiftGranuleDict, s: *const u8, len: u32) -> u32 {
    if d.n == 0 {
        return 0;
    }
    // SAFETY: `d.off` holds `d.n + 1` monotonically non-decreasing offsets into `d.bytes`.
    let offs = unsafe { slice::from_raw_parts(d.off, (d.n as usize) + 1) };
    let mut lo = 0usize;
    let mut hi = d.n as usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (o0, o1) = (offs[mid], offs[mid + 1]);
        // SAFETY: `d.bytes[o0..o1]` and `s[..len]` are valid string slices.
        let cmp =
            unsafe { sift_f2_str_cmp(d.bytes.add(o0 as usize).cast(), o1 - o0, s.cast(), len) };
        if cmp < 0 {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo < d.n as usize {
        let (o0, o1) = (offs[lo], offs[lo + 1]);
        // SAFETY: `d.bytes[o0..o1]` and `s[..len]` are valid string slices.
        if unsafe { sift_f2_str_cmp(d.bytes.add(o0 as usize).cast(), o1 - o0, s.cast(), len) } == 0
        {
            return lo as u32;
        }
    }
    d.n
}

unsafe fn dict_to_strings(
    v: &mut CColView,
    n: usize,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    // SAFETY: allocates string pointer & length arrays in `cx` and materializes dictionary codes.
    unsafe {
        let s: *mut *const u8 =
            r3_alloc(cx, n.max(1) * size_of::<*const u8>(), true, false)?.cast();
        let slen: *mut u32 = r3_alloc(cx, n.max(1) * size_of::<u32>(), true, false)?.cast();
        let dict = &*v.dict;
        let isnull = slice::from_raw_parts(v.isnull, n);
        let dcode = slice::from_raw_parts(v.dcode, n);
        let offs = slice::from_raw_parts(dict.off, (dict.n as usize) + 1);
        let dst_s = slice::from_raw_parts_mut(s, n);
        let dst_slen = slice::from_raw_parts_mut(slen, n);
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

unsafe fn put_cell(
    v: &mut CColView,
    p: &CSiftColDeltaPatch,
    n: usize,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let r = p.row_ordinal as usize;
    let isnull = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
    if !v.keyp.is_null() {
        // SAFETY: `r < n` within mutable `keyp` array.
        unsafe { *v.keyp.cast_mut().add(r) = (p.flags & SIFT_CDCOL_KEY_ABSENT) == 0 };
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
    // SAFETY: `v`'s owned column arrays have length `n > r`.
    unsafe {
        *v.isnull.cast_mut().add(r) = isnull;
        *v.tag.cast_mut().add(r) = if (p.flags & SIFT_CDCOL_HAS_TAG) != 0 {
            p.tag
        } else {
            0
        };
        if v.kind == SIFT_CELL_INT {
            *v.i.cast_mut().add(r) = if isnull { 0 } else { p.val_bits as i64 };
        } else if v.kind == SIFT_CELL_F8 {
            *v.f.cast_mut().add(r) = if isnull {
                0.0
            } else {
                f64::from_bits(p.val_bits)
            };
        } else {
            if !v.dcode.is_null() {
                let dict = &*v.dict;
                let code = if isnull {
                    0
                } else {
                    dict_code(dict, p.val_bits as usize as *const u8, u32::from(p.vlen))
                };
                if code < dict.n {
                    *v.dcode.cast_mut().add(r) = code;
                    return Ok(());
                }
                dict_to_strings(v, n, cx)?;
            }
            *v.s.cast_mut().add(r) = if isnull {
                ptr::null()
            } else {
                p.val_bits as usize as *const core::ffi::c_char
            };
            *v.slen.cast_mut().add(r) = if isnull { 0 } else { u32::from(p.vlen) };
        }
    }
    Ok(())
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

unsafe fn remap_tids_inner(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
) -> Result<(), SiftError> {
    if tids.is_null() {
        return Ok(());
    }
    let mut it = CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); 4],
        end: [ptr::null(); 4],
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_col_delta_patches_of(&mut it, gm, SIFT_CD_ATT_TID_REMAP) };
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { patch_next(&mut it) };
        if p.is_null() {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pr = unsafe { &*p };
        patch_check(pr, n)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *tids.add(pr.row_ordinal as usize) = pr.val_bits };
    }
    Ok(())
}

/// FFI entrypoint for `sift_cdi_remap_tids`.
///
/// # Safety
/// `gm`, `tids`, `err` must be valid or null as appropriate.
pub unsafe extern "C" fn sift_rs_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    ffi_guard!(err, { unsafe { remap_tids_inner(gm, tids, n) } })
}

unsafe fn resize_elem_arr_inner(
    src: *const c_void,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> Result<*mut u8, SiftError> {
    let new_total = (total - old_cnt + new_cnt) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dst = unsafe { r3_alloc(cx, new_total.max(1) * esz, true, false)? };
    if !src.is_null() {
        let src_b = src.cast::<u8>();
        if off > 0 {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(src_b, dst, (off as usize) * esz) };
        }
        if total > off + old_cnt {
            let tail = (total - off - old_cnt) as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    src_b.add(((off + old_cnt) as usize) * esz),
                    dst.add(((off + new_cnt) as usize) * esz),
                    tail * esz,
                );
            }
        }
    }
    Ok(dst)
}

/// FFI entrypoint for `sift_cdi_resize_elem_arr`.
///
/// # Safety
/// `cx` and `out` must be valid; `src` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_cdi_resize_elem_arr(
    src: *const c_void,
    esz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dst = unsafe { resize_elem_arr_inner(src, esz, off, old_cnt, new_cnt, total, cx)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = dst.cast() };
        Ok(())
    })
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
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        *slot = unsafe {
            resize_elem_arr_inner(
                (*slot).cast(),
                size_of::<T>(),
                off,
                old_cnt,
                new_cnt,
                total,
                cx,
            )?
            .cast()
        };
    }
    Ok(())
}

unsafe fn copy_view_resize(
    v: &mut CColView,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        resize_view_field(&mut v.isnull, off, old_cnt, new_cnt, total, cx)?;
        resize_view_field(&mut v.tag, off, old_cnt, new_cnt, total, cx)?;
        resize_view_field(&mut v.keyp, off, old_cnt, new_cnt, total, cx)?;
        if v.kind == SIFT_CELL_INT {
            resize_view_field(&mut v.i, off, old_cnt, new_cnt, total, cx)?;
        } else if v.kind == SIFT_CELL_F8 {
            resize_view_field(&mut v.f, off, old_cnt, new_cnt, total, cx)?;
        } else if !v.s.is_null() {
            resize_view_field(&mut v.s, off, old_cnt, new_cnt, total, cx)?;
            resize_view_field(&mut v.slen, off, old_cnt, new_cnt, total, cx)?;
        }
        if !v.xpay.is_null() {
            resize_view_field(&mut v.xpay, off, old_cnt, new_cnt, total, cx)?;
            resize_view_field(&mut v.xplen, off, old_cnt, new_cnt, total, cx)?;
        }
    }
    Ok(())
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
    let mut cur = patch.val_bits as usize as *const u8;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let end = unsafe { cur.add(patch.vlen as usize) };
    // SAFETY: `cur` and `end` bound the serialized group payload.
    let Some(nleaves) = (unsafe { read_group_nleaves(&mut cur, end) }) else {
        return Ok(());
    };
    let mut elem_off = 0u32;
    let mut elem_total = 0u32;
    for _ in 0..nleaves {
        // SAFETY: `cur` and `end` bound the serialized group payload.
        let Some((leaf_idx, kind, is_elem, count)) =
            (unsafe { read_group_leaf_hdr(&mut cur, end) })
        else {
            return Ok(());
        };
        let apply_one = |elem_idx: u32,
                         cell_opt: Option<&CSiftCell>,
                         elem_off: &mut u32,
                         elem_total: &mut u32,
                         copied: &mut [bool]|
         -> Result<(), SiftError> {
            if c_int::from(leaf_idx) >= ncols {
                return Ok(());
            }
            let li = leaf_idx as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let v = unsafe { &mut *views.add(li) };
            if v.isnull.is_null() && v.keyp.is_null() {
                return Ok(());
            }
            let (idx, view_n) = if is_elem {
                if parent.is_null() {
                    return Ok(());
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let pcol = unsafe { *parent.add(li) };
                if pcol < 0 || c_int::from(pcol) >= ncols {
                    return Ok(());
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let pv = unsafe { &*orig_views.add(pcol as usize) };
                if pv.isnull.is_null() || pv.i.is_null() {
                    return Ok(());
                }
                if elem_idx == 0 {
                    let mut off = 0u32;
                    let mut old_cnt = 0u32;
                    let mut total = 0u32;
                    let target_r = usize::from(patch.row_ordinal);
                    for i in 0..n as usize {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let c = if unsafe { *pv.isnull.add(i) } {
                            0
                        } else {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *pv.i.add(i) as u32 }
                        };
                        if i < target_r {
                            off += c;
                        } else if i == target_r {
                            old_cnt = c;
                        }
                        total += c;
                    }
                    *elem_off = off;
                    *elem_total = total - old_cnt + count;
                    if count != old_cnt {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { copy_view_resize(v, off, old_cnt, count, total, cx)? };
                        copied[li] = true;
                    } else if !copied[li] {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { copy_view(v, total as usize, cx)? };
                        copied[li] = true;
                    }
                }
                if count == 0 {
                    return Ok(());
                }
                ((*elem_off + elem_idx) as usize, *elem_total as usize)
            } else {
                if elem_idx != 0 {
                    return Ok(());
                }
                if !copied[li] {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { copy_view(v, n as usize, cx)? };
                    copied[li] = true;
                }
                (usize::from(patch.row_ordinal), n as usize)
            };
            let Some(cell) = cell_opt else {
                return Err(SiftError::InvalidParam {
                    msg: "non-empty group element must carry cell".to_owned(),
                });
            };
            let sp = CSiftColDeltaPatch {
                row_ordinal: idx as u16,
                attnum: (leaf_idx + 1) as i16,
                flags: pack_col_flags(cell.isnull, kind)
                    | if cell.tag != 0 { SIFT_CDCOL_HAS_TAG } else { 0 },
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
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { put_cell(v, &sp, view_n, cx)? };
            if !cell.xp.is_null() {
                if v.xpay.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    v.xpay = unsafe {
                        r3_alloc(cx, view_n.max(1) * size_of::<*const u8>(), true, false)?.cast()
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    v.xplen = unsafe {
                        r3_alloc(cx, view_n.max(1) * size_of::<u32>(), true, false)?.cast()
                    };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *v.xpay.cast_mut().add(idx) = cell.xp.cast();
                    *v.xplen.cast_mut().add(idx) = cell.xplen;
                }
            } else if !v.xpay.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *v.xpay.cast_mut().add(idx) = ptr::null();
                    *v.xplen.cast_mut().add(idx) = 0;
                }
            }
            Ok(())
        };
        if is_elem && count == 0 {
            apply_one(0, None, &mut elem_off, &mut elem_total, copied)?;
            continue;
        }
        for j in 0..count {
            let mut cell = CSiftCell::default();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            if !unsafe { sift_cdi_decode_group_cell(&mut cur, end, kind, &mut cell) } {
                return Ok(());
            }
            apply_one(j, Some(&cell), &mut elem_off, &mut elem_total, copied)?;
        }
    }
    Ok(())
}
