mod elements;
pub mod exports;
use super::super::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftColDeltaPatchIter, sift_col_delta_patches_all,
    sift_col_delta_patches_of,
};
use super::super::corrupt_index_err;
use super::*;
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KEY_ABSENT,
    SIFT_CELL_F8, SIFT_CELL_INT, col_kind,
};
use core::cmp::Ordering;
use core::ffi::c_int;
use sift_pg_base::{
    guard::{opt_slice, opt_slice_mut},
    pg::McxtOps,
    zero::FromZeros,
};

use core::ptr;
use elements::{PatchedElements, SpanChange, splice, splice_view};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
/* ---- view patching ---- */
unsafe fn dict_code(d: &CSiftGranuleDict, value: &[u8]) -> u32 {
    unsafe {
        if d.n == 0 {
            return 0;
        }
        let offsets = opt_slice(d.off, d.n as usize + 1);
        let bytes = opt_slice(d.bytes.cast::<u8>(), offsets[d.n as usize] as usize);
        let word = |i: usize| &bytes[offsets[i] as usize..offsets[i + 1] as usize];
        let pos = sift_host::sort::partition_point_usize(0, d.n as usize, |mid| word(mid) < value);
        if pos < d.n as usize && word(pos) == value { pos as u32 } else { d.n }
    }
}
unsafe fn dict_to_strings(v: &mut CColView, n: usize, cx: &HostMemCtx) -> Result<(), SiftError> {
    unsafe {
        let dst_s = cx.alloc_zeroed_slice(n.max(1))?;
        let dst_slen = cx.alloc_zeroed_slice(n.max(1))?;
        let dict = &*v.dict;
        let isnull = sift_pg_base::guard::opt_slice(v.isnull, n);
        let dcode = sift_pg_base::guard::opt_slice(v.dcode, n);
        let offs = sift_pg_base::guard::opt_slice(dict.off, (dict.n as usize) + 1);
        for r in 0..n {
            if !isnull[r] {
                let code = dcode[r] as usize;
                let (o0, o1) = (offs[code], offs[code + 1]);
                dst_s[r] = dict.bytes.add(o0 as usize).cast();
                dst_slen[r] = o1 - o0;
            }
        }
        v.s = dst_s.as_ptr();
        v.slen = dst_slen.as_ptr();
        v.dcode = ptr::null();
        v.dict = ptr::null();
    }
    Ok(())
}
/// Puts a cell of kind `kind` in place of value `at` of a view of `n` values.
unsafe fn put_cell(
    v: &mut CColView,
    (attnum, kind): (i16, u32),
    cell: &CSiftCell,
    at: usize,
    n: usize,
    cx: &HostMemCtx,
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
        opt_slice_mut(v.isnull.cast_mut(), n)[at] = cell.isnull;
        opt_slice_mut(v.tag.cast_mut(), n)[at] = cell.tag;
        if kind == SIFT_CELL_INT {
            opt_slice_mut(v.i.cast_mut(), n)[at] = if cell.isnull { 0 } else { cell.i };
        } else if kind == SIFT_CELL_F8 {
            opt_slice_mut(v.f.cast_mut(), n)[at] = if cell.isnull { 0.0 } else { cell.f };
        } else {
            if !v.dcode.is_null() {
                let dict = &*v.dict;
                let code = if cell.isnull { 0 } else { dict_code(dict, opt_slice(cell.s.cast(), cell.slen as usize)) };
                if code < dict.n {
                    opt_slice_mut(v.dcode.cast_mut(), n)[at] = code;
                    return Ok(());
                }
                dict_to_strings(v, n, cx)?;
            }
            opt_slice_mut(v.s.cast_mut(), n)[at] = if cell.isnull { ptr::null() } else { cell.s };
            opt_slice_mut(v.slen.cast_mut(), n)[at] = if cell.isnull { 0 } else { cell.slen };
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
    cx: &HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        if !v.keyp.is_null() {
            opt_slice_mut(v.keyp.cast_mut(), n)[at] = true;
        }
        put_cell(v, (leaf as i16 + 1, kind), cell, at, n, cx)?;
        if v.xpay.is_null() && !cell.xp.is_null() {
            v.xpay = cx.alloc_zeroed_slice(n)?.as_ptr();
            v.xplen = cx.alloc_zeroed_slice(n)?.as_ptr();
        }
        if !v.xpay.is_null() {
            opt_slice_mut(v.xpay.cast_mut(), n)[at] = cell.xp;
            opt_slice_mut(v.xplen.cast_mut(), n)[at] = cell.xplen;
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
pub unsafe fn sift_rs_cdi_remap_tids(gm: &CSiftColDeltaGranMap, tids: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        let mut it = CSiftColDeltaPatchIter { n: 0, at: [ptr::null(); 4], end: [ptr::null(); 4] };
        sift_col_delta_patches_of(&mut it, Some(gm), SIFT_CD_ATT_TID_REMAP);
        while let Some(pr) = patch_next(&mut it) {
            patch_check(pr, tids.len() as i32)?;
            tids[pr.row_ordinal as usize] = pr.val_bits;
        }
        Ok(())
    }
}
pub fn sift_rs_cdi_resize_elem_arr<'a, T: Copy + FromZeros>(
    src: Option<&[T]>,
    (off, old, new, total): (u32, u32, u32, u32),
    cx: &'a HostMemCtx,
) -> Result<&'a mut [T], SiftError> {
    splice(src, &[SpanChange::single(off as usize, old as usize, new as usize)], total as usize, T::new_zeroed(), cx)
}
