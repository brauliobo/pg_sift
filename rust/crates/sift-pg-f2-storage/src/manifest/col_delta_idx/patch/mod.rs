mod elements;
pub mod exports;
use super::super::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use super::super::{corrupt_index_err, sift_r3_current_mcxt, try_alloc};
use super::*;
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KEY_ABSENT,
    SIFT_CELL_F8, SIFT_CELL_INT, col_kind,
};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use elements::{PatchedElements, SpanChange, splice, splice_view};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
/* ---- view patching ---- */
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
/// Puts a cell of kind `kind` in place of value `at` of a view of `n` values.
unsafe fn put_cell(
    v: &mut CColView,
    (attnum, kind): (i16, u32),
    cell: &CSiftCell,
    at: usize,
    n: usize,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        if v.isnull.is_null() {
            return Ok(());
        }
        if kind != v.kind {
            return Err(corrupt_index_err(format!(
                "corrupt column delta: a patch of leaf {attnum} holds cell kind {kind}, the leaf holds {}",
                v.kind
            )));
        }
        set(v.isnull, n, at, cell.isnull);
        set(v.tag, n, at, cell.tag);
        if kind == SIFT_CELL_INT {
            set(v.i, n, at, if cell.isnull { 0 } else { cell.i });
        } else if kind == SIFT_CELL_F8 {
            set(v.f, n, at, if cell.isnull { 0.0 } else { cell.f });
        } else {
            if !v.dcode.is_null() {
                let dict = &*v.dict;
                let code = if cell.isnull { 0 } else { dict_code(dict, cell.s.cast(), cell.slen) };
                if code < dict.n {
                    set(v.dcode, n, at, code);
                    return Ok(());
                }
                dict_to_strings(v, n, cx)?;
            }
            set(v.s, n, at, if cell.isnull { ptr::null() } else { cell.s });
            set(v.slen, n, at, if cell.isnull { 0 } else { cell.slen });
        }
        Ok(())
    }
}
/// Puts a cell of a group, with the bytes of a value that is not of the kind of its leaf.
unsafe fn put_group_cell_of(
    v: &mut CColView,
    (leaf, kind): (u16, u32),
    cell: &CSiftCell,
    at: usize,
    n: usize,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        if !v.keyp.is_null() {
            set(v.keyp, n, at, true);
        }
        put_cell(v, (leaf as i16 + 1, kind), cell, at, n, cx)?;
        if v.xpay.is_null() && !cell.xp.is_null() {
            v.xpay = try_alloc(cx, n * size_of::<*const u8>(), true, false)?.cast();
            v.xplen = try_alloc(cx, n * size_of::<u32>(), true, false)?.cast();
        }
        if !v.xpay.is_null() {
            set(v.xpay, n, at, cell.xp);
            set(v.xplen, n, at, cell.xplen);
        }
        Ok(())
    }
}
fn is_loaded(v: &CColView) -> bool {
    !v.isnull.is_null() || !v.keyp.is_null()
}
fn is_group(patch: &CSiftColDeltaPatch) -> bool {
    (patch.flags & SIFT_CDCOL_GROUP_REPLACE) != 0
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
pub unsafe fn sift_rs_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
) -> Result<(), SiftError> {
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
    let [off, old, new, total] = [off, old_cnt, new_cnt, total].map(|n| n as usize * esz);
    *out = unsafe { splice(src, &[SpanChange::single(off, old, new)], total, 0, cx)? }.cast();
    Ok(())
}
