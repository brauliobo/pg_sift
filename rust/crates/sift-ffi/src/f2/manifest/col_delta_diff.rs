//! Live C-ABI cutover replacing `src/col/f2/col_delta/diff.c`.
//!
//! Attribute byte-equality diffing, partial-index predicate transitions,
//! cell/leaf/array diffing, index column-delta admission, and group-replace
//! fallback orchestration.

use crate::f2::manifest::col_delta_idx::sift_cdi_encode_group;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2::manifest::col_delta_types::{
    CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_DELTA_MAX_PAYLOAD,
};
use crate::ffi_guard;

use super::col_delta_idx::CSiftColSchema;
use super::r3_alloc;

const SIFT_F2_DIFF_MAX_LEAVES: usize = 9;
use crate::f2::manifest::common::SIFT_COL_DELTA_MIN_LIVE_ATTRS;
const SIFT_COL_DELTA_MAX_RATIO_NUM: c_int = 3;
const SIFT_COL_DELTA_MAX_RATIO_DEN: c_int = 4;
const SIFT_COL_DELTA_MAX_COLS_INDEX: c_int = 12;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_DELTA_MAX_PAGES;

const SIFT_PRED_NEITHER: c_int = 0;
const SIFT_PRED_ENTERED: c_int = 1;
const SIFT_PRED_EXITED: c_int = 2;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PRED_BOTH;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2AttDesc {
    pub attlen: i16,
    pub attbyval: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2LeafDiff {
    pub nchanged: c_int,
    pub rejected: bool,
    pub leaf: [i16; SIFT_F2_DIFF_MAX_LEAVES],
    pub cell: [CSiftCell; SIFT_F2_DIFF_MAX_LEAVES],
    pub group_replace: [bool; SIFT_F2_DIFF_MAX_LEAVES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2DiffResult {
    pub pred: c_int,
    pub key_changed: bool,
    pub nchanged_atts: c_int,
    pub leaves: CSiftF2LeafDiff,
}

use crate::f2d_storage_ffi::stor_pg::{sift_r3_diff_update_try, sift_r3_diff_varlena_fast_equal};

/// Direct C-ABI export replacing `sift_f2_att_diff`.
///
/// # Safety
/// All arrays must have at least `natts` valid elements (`natts <= 64`).
pub(crate) unsafe extern "C" fn sift_f2_att_diff(
    atts: *const CSiftF2AttDesc,
    natts: c_int,
    oldv: *const usize,
    oldnull: *const bool,
    newv: *const usize,
    newnull: *const bool,
) -> u64 {
    let mut mask = 0u64;
    for a in 0..natts.max(0) as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let on = unsafe { *oldnull.add(a) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nn = unsafe { *newnull.add(a) };
        let eq = if on || nn {
            on && nn
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let att = unsafe { &*atts.add(a) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ov = unsafe { *oldv.add(a) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let nv = unsafe { *newv.add(a) };
            if att.attbyval {
                ov == nv
            } else if att.attlen > 0 {
                let len = att.attlen as usize;
                // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                let oa = unsafe { slice::from_raw_parts(ov as *const u8, len) };
                // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                let na = unsafe { slice::from_raw_parts(nv as *const u8, len) };
                oa == na
            } else if att.attlen == -1 {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_diff_varlena_fast_equal(ov, nv) }
            } else {
                false
            }
        };
        if !eq {
            mask |= 1u64 << a;
        }
    }
    mask
}

/// Direct C-ABI export replacing `sift_f2_pred_move`.
pub(crate) fn sift_f2_pred_move(old_in: bool, new_in: bool) -> c_int {
    if old_in {
        if new_in {
            SIFT_PRED_BOTH
        } else {
            SIFT_PRED_EXITED
        }
    } else if new_in {
        SIFT_PRED_ENTERED
    } else {
        SIFT_PRED_NEITHER
    }
}

#[inline]
unsafe fn cell_same(kind: u32, a: &CSiftCell, b: &CSiftCell) -> bool {
    if a.isnull != b.isnull || a.tag != b.tag {
        return false;
    }
    if !a.xp.is_null() || !b.xp.is_null() {
        if a.xplen != b.xplen || a.xp.is_null() || b.xp.is_null() {
            return false;
        }
        let len = a.xplen as usize;
        if len == 0 {
            return true;
        }
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        return unsafe { slice::from_raw_parts(a.xp, len) == slice::from_raw_parts(b.xp, len) };
    }
    if a.isnull {
        return true;
    }
    if kind == SIFT_CELL_INT {
        return a.i == b.i;
    }
    if kind == SIFT_CELL_F8 {
        return a.f.to_bits() == b.f.to_bits();
    }
    if a.slen != b.slen {
        return false;
    }
    let len = a.slen as usize;
    if len == 0 {
        return true;
    }
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    unsafe { slice::from_raw_parts(a.s, len) == slice::from_raw_parts(b.s, len) }
}

/// Direct C-ABI export replacing `sift_f2_leaf_diff`.
///
/// # Safety
/// All arrays must be valid for `ncols` entries; `out` writable.
pub(crate) unsafe fn sift_f2_leaf_diff(
    kinds: *const u32,
    parent: *const i16,
    want: *const bool,
    ncols: c_int,
    oldc: *const CSiftCell,
    olde: *const *mut CSiftCell,
    newc: *const CSiftCell,
    newe: *const *mut CSiftCell,
    out: *mut CSiftF2LeafDiff,
) {
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let res = unsafe { &mut *out };
    let nc = ncols.max(0) as usize;
    let mut is_len = vec![false; nc.max(1)];
    for c in 0..nc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { *parent.add(c) };
        if p >= 0 {
            is_len[p as usize] = true;
        }
    }
    for (c, &is_len_c) in is_len.iter().enumerate().take(nc) {
        if res.rejected {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { *want.add(c) } {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { *parent.add(c) };
        if p >= 0 {
            let g = p as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ng = unsafe { &*newc.add(g) };
            let n = if ng.isnull { 0 } else { ng.i };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let same_len = unsafe { cell_same(*kinds.add(g), &*oldc.add(g), ng) };
            let mut same_elems = true;
            if same_len && n > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let kind = unsafe { *kinds.add(c) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let oe = unsafe { *olde.add(c) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ne = unsafe { *newe.add(c) };
                for j in 0..n as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if !unsafe { cell_same(kind, &*oe.add(j), &*ne.add(j)) } {
                        same_elems = false;
                        break;
                    }
                }
            }
            if !same_len || !same_elems {
                res.rejected = true;
            }
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let oc = unsafe { &*oldc.add(c) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nc_cell = unsafe { &*newc.add(c) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { cell_same(*kinds.add(c), oc, nc_cell) } {
            continue;
        }
        if is_len_c
            || !nc_cell.xp.is_null()
            || !oc.xp.is_null()
            || (res.nchanged as usize) == SIFT_F2_DIFF_MAX_LEAVES
        {
            res.rejected = true;
        } else {
            let idx = res.nchanged as usize;
            res.leaf[idx] = c as i16;
            res.cell[idx] = *nc_cell;
            res.nchanged += 1;
        }
    }
}

/// Direct C-ABI export replacing `sift_f2_col_delta_admit_index`.
pub(crate) fn sift_f2_col_delta_admit_index(
    nchanged_leaves: c_int,
    total_leaves: c_int,
    payload_bytes: u32,
    chain_pages: u32,
    staged_pages: u32,
) -> bool {
    if chain_pages.wrapping_add(staged_pages) >= SIFT_COL_DELTA_MAX_PAGES {
        return false;
    }
    if nchanged_leaves == 0 {
        return true;
    }
    if nchanged_leaves > SIFT_COL_DELTA_MAX_COLS_INDEX {
        return false;
    }
    let cols_fit = total_leaves >= SIFT_COL_DELTA_MIN_LIVE_ATTRS
        && nchanged_leaves
            <= (total_leaves * SIFT_COL_DELTA_MAX_RATIO_NUM / SIFT_COL_DELTA_MAX_RATIO_DEN).max(1);
    if !cols_fit {
        return false;
    }
    (payload_bytes as usize) <= SIFT_COL_DELTA_MAX_PAYLOAD
}

/// Pure Rust helper called from `sift_r3_diff_update_try` to run `try_group_replace`,
/// `key_attribute_changed`, and `own_strings`.
///
/// # Safety
/// All pointers must be valid for the duration of the diff call.
pub(crate) unsafe fn sift_rs_diff_finish_shred(
    schema: *const CSiftColSchema,
    kinds: *const u32,
    parent: *const i16,
    ncols: c_int,
    natts: c_int,
    att_is_jsonb: *const bool,
    nkey: c_int,
    key_cols: *const u16,
    changed: u64,
    want: *const bool,
    oc: *const CSiftCell,
    oe: *const *mut CSiftCell,
    nc: *const CSiftCell,
    ne: *const *mut CSiftCell,
    out_cx: *mut HostMemCtx,
    res: *mut CSiftF2DiffResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let out = unsafe { &mut *res };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2_leaf_diff(kinds, parent, want, ncols, oc, oe, nc, ne, &mut out.leaves) };
        if out.leaves.rejected {
            let mut gr = CSiftF2LeafDiff {
                nchanged: 0,
                rejected: false,
                leaf: [0; SIFT_F2_DIFF_MAX_LEAVES],
                cell: [CSiftCell::default(); SIFT_F2_DIFF_MAX_LEAVES],
                group_replace: [false; SIFT_F2_DIFF_MAX_LEAVES],
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cols = unsafe { (*schema).cols };
            for a in 0..natts.max(0) as usize {
                if gr.rejected {
                    break;
                }
                if ((changed >> a) & 1) == 0 {
                    continue;
                }
                let attno = (a + 1) as c_int;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let has_group = unsafe { *att_is_jsonb.add(a) } && {
                    let mut found = false;
                    for c in 0..ncols.max(0) as usize {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        if c_int::from(unsafe { (*cols.add(c)).attno }) == attno
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            && unsafe { *parent.add(c) } >= 0
                        {
                            found = true;
                            break;
                        }
                    }
                    found
                };
                if has_group {
                    let mut tmp = vec![0u8; SIFT_COL_DELTA_MAX_PAYLOAD];
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let len = unsafe {
                        sift_cdi_encode_group(
                            tmp.as_mut_ptr(),
                            SIFT_COL_DELTA_MAX_PAYLOAD as u32,
                            schema,
                            kinds,
                            parent,
                            ncols,
                            attno,
                            nc,
                            ne,
                        )
                    };
                    let mut first: c_int = -1;
                    for c in 0..ncols.max(0) as usize {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        if c_int::from(unsafe { (*cols.add(c)).attno }) == attno {
                            first = c as c_int;
                            break;
                        }
                    }
                    if len == 0 || first < 0 {
                        gr.rejected = true;
                        break;
                    }
                    let mut otmp = vec![0u8; SIFT_COL_DELTA_MAX_PAYLOAD];
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let olen = unsafe {
                        sift_cdi_encode_group(
                            otmp.as_mut_ptr(),
                            SIFT_COL_DELTA_MAX_PAYLOAD as u32,
                            schema,
                            kinds,
                            parent,
                            ncols,
                            attno,
                            oc,
                            oe,
                        )
                    };
                    if olen == len && otmp[..len as usize] == tmp[..len as usize] {
                        continue;
                    }
                    if (gr.nchanged as usize) == SIFT_F2_DIFF_MAX_LEAVES {
                        gr.rejected = true;
                        break;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let buf = unsafe { r3_alloc(out_cx, len as usize, false, false)? };
                    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                    unsafe { ptr::copy_nonoverlapping(tmp.as_ptr(), buf, len as usize) };
                    let idx = gr.nchanged as usize;
                    gr.leaf[idx] = first as i16;
                    gr.cell[idx] = CSiftCell {
                        s: buf.cast(),
                        slen: len,
                        isnull: false,
                        ..CSiftCell::default()
                    };
                    gr.group_replace[idx] = true;
                    gr.nchanged += 1;
                } else {
                    let mut want_att = vec![false; ncols.max(1) as usize];
                    for (c, want_c) in want_att.iter_mut().enumerate().take(ncols.max(0) as usize) {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        *want_c = c_int::from(unsafe { (*cols.add(c)).attno }) == attno;
                    }
                    let mut sub = CSiftF2LeafDiff {
                        nchanged: 0,
                        rejected: false,
                        leaf: [0; SIFT_F2_DIFF_MAX_LEAVES],
                        cell: [CSiftCell::default(); SIFT_F2_DIFF_MAX_LEAVES],
                        group_replace: [false; SIFT_F2_DIFF_MAX_LEAVES],
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_f2_leaf_diff(
                            kinds,
                            parent,
                            want_att.as_ptr(),
                            ncols,
                            oc,
                            oe,
                            nc,
                            ne,
                            &mut sub,
                        );
                    }
                    if sub.rejected
                        || (gr.nchanged + sub.nchanged) as usize > SIFT_F2_DIFF_MAX_LEAVES
                    {
                        gr.rejected = true;
                        break;
                    }
                    for i in 0..sub.nchanged as usize {
                        let idx = gr.nchanged as usize;
                        gr.leaf[idx] = sub.leaf[i];
                        gr.cell[idx] = sub.cell[i];
                        gr.group_replace[idx] = false;
                        gr.nchanged += 1;
                    }
                }
            }
            if !gr.rejected {
                out.leaves = gr;
            }
        }
        let mut key_changed = false;
        for k in 0..nkey.max(0) as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let c = unsafe { *key_cols.add(k) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { *want.add(c) }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && !unsafe { cell_same(*kinds.add(c), &*oc.add(c), &*nc.add(c)) }
            {
                key_changed = true;
                break;
            }
        }
        out.key_changed = key_changed;
        for i in 0..out.leaves.nchanged as usize {
            let lf = out.leaves.leaf[i] as usize;
            if !out.leaves.group_replace[i]
                && !out.leaves.cell[i].isnull
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && unsafe { *kinds.add(lf) } == SIFT_CELL_STR
            {
                let slen = out.leaves.cell[i].slen as usize;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let dst = unsafe { r3_alloc(out_cx, slen.max(1), false, false)? };
                if slen > 0 {
                    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                    unsafe {
                        ptr::copy_nonoverlapping(out.leaves.cell[i].s.cast::<u8>(), dst, slen)
                    };
                }
                out.leaves.cell[i].s = dst.cast();
            }
        }
        let _ = size_of::<CSiftF2AttDesc>();
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_diff_update`.
///
/// # Safety
/// `env`, `oldt`, `newt`, `res` must be valid per `sift_f2_diff_update`.
pub(crate) unsafe fn sift_f2_diff_update(
    env: *const c_void,
    oldt: *const c_void,
    newt: *const c_void,
    res: *mut CSiftF2DiffResult,
) {
    // SAFETY: `SiftF2DiffEnv::index` is the first field (offset 0) of `env`.
    let index = unsafe { *env.cast::<*mut c_void>() };
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(index, |eb| {
            sift_rs_f2_diff_update(env, oldt, newt, res, eb)
        });
    }
}

/// FFI entrypoint for `sift_f2_diff_update`.
///
/// # Safety
/// `env`, `oldt`, `newt`, `res` must be valid; `err` valid or null.
pub(crate) unsafe fn sift_rs_f2_diff_update(
    env: *const c_void,
    oldt: *const c_void,
    newt: *const c_void,
    res: *mut CSiftF2DiffResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_diff_update_try(env, oldt, newt, res, eb) }
        })?;
        Ok(())
    })
}
