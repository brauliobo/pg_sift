//! C-ABI FFI cutover for `src/col/f2/agg/preagg_patch.c` (`col/f2/agg/preagg_internal.h`):
//! Column-delta patch eligibility and measure cell repatching for SEC_PREAGG v2 granules.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_patch_agg_at, sift_f2e_pg_patch_check_view, sift_f2e_pg_patch_collect_int_meas,
    sift_f2e_pg_repatch_apply, sift_f2e_pg_repatch_view,
};
use core::ffi::{c_int, c_void};
use core::ptr;

use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use sift_abi::SiftErrBuf;

use crate::f2::agg::consts::ASRC_MEAS;
use crate::f2::agg::consts::ASRC_RESIDUAL;
use crate::f2::agg::consts::SIFT_PMEAS_INT64;

/// Extracted patch-check inputs for `sift_agg_preagg_patch_answerable`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPatchCheckView {
    pub patch_attnum_bloom: u64,
    pub patch_attno: *const i16,
    pub nkeys: c_int,
    pub key_leaf: *const c_int,
    pub naggs: c_int,
    pub agg_leaf: *const c_int,
    pub cd: *const CSiftPreaggCubeDesc,
    pub reads_minmax: u32,
    pub star_leaves_n: c_int,
    pub star_leaves: [c_int; 64],
    pub fcol_leaves_n: c_int,
    pub fcol_leaves: [c_int; 64],
}

impl Default for CPatchCheckView {
    fn default() -> Self {
        Self {
            patch_attnum_bloom: 0,
            patch_attno: ptr::null(),
            nkeys: 0,
            key_leaf: ptr::null(),
            naggs: 0,
            agg_leaf: ptr::null(),
            cd: ptr::null(),
            reads_minmax: 0,
            star_leaves_n: 0,
            star_leaves: [0; 64],
            fcol_leaves_n: 0,
            fcol_leaves: [0; 64],
        }
    }
}

/// Extracted inputs for `sift_agg_preagg_repatch_cells`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRepatchView {
    pub cd: *const CSiftPreaggCubeDesc,
    pub naggs: c_int,
    pub agg_leaf: *const c_int,
    pub nrows: u32,
    pub part_ncols: u32,
    pub patch_attnum_bloom: u64,
    pub patch_attno: *const i16,
}

impl Default for CRepatchView {
    fn default() -> Self {
        Self {
            cd: ptr::null(),
            naggs: 0,
            agg_leaf: ptr::null(),
            nrows: 0,
            part_ncols: 0,
            patch_attnum_bloom: 0,
            patch_attno: ptr::null(),
        }
    }
}

use crate::f2e_f2agg_ffi::preagg_core_ffi::pred::sift_agg_preagg_quals_patched;

#[inline]
fn sift_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as i32 as u32) & 63)
}

#[inline]
unsafe fn leaf_patched(bloom: u64, patch_attno: *const i16, leaf: c_int) -> bool {
    if leaf < 0 {
        return false;
    }
    if patch_attno.is_null() {
        return true;
    }
    // SAFETY: `leaf` is a valid scan leaf index.
    let att = unsafe { *patch_attno.add(leaf as usize) };
    (bloom & sift_cd_att_bit(att)) != 0
}

/// Return true when a column-delta-patched granule can still be answered by the cube.
///
/// # Safety
/// `pa`, `pb`, and `o` must be valid pointers.
pub unsafe fn sift_agg_preagg_patch_answerable(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: `o` is valid.
    let oref = unsafe { &*o };
    if oref.patch.is_null() {
        return true;
    }
    if oref.patch_attno.is_null() {
        return false;
    }
    let mut v = CPatchCheckView::default();
    // SAFETY: extracts fields from valid pointers.
    unsafe { sift_f2e_pg_patch_check_view(pa, pb, o, &mut v) };

    for i in 0..v.nkeys {
        // SAFETY: `i < v.nkeys` and `patch_attno` covers scan leaves.
        let patched = unsafe {
            let kl = *v.key_leaf.add(i as usize);
            kl >= 0 && leaf_patched(v.patch_attnum_bloom, v.patch_attno, kl)
        };
        if patched {
            return false;
        }
    }
    for i in 0..(v.star_leaves_n as usize) {
        // SAFETY: `star_leaves[i]` is a scan leaf.
        if unsafe { leaf_patched(v.patch_attnum_bloom, v.patch_attno, v.star_leaves[i]) } {
            return false;
        }
    }
    for k in 0..oref.npreds {
        // SAFETY: `k < oref.npreds` and `col` is a scan leaf.
        let patched = unsafe {
            let col = (*oref.preds.add(k as usize)).col;
            leaf_patched(v.patch_attnum_bloom, v.patch_attno, col)
        };
        if patched {
            return false;
        }
    }
    // SAFETY: calls C qual patch check.
    if !unsafe { sift_agg_preagg_quals_patched(pb, o) } {
        return false;
    }
    // SAFETY: `v.cd` is valid.
    let cd = unsafe { &*v.cd };
    for j in 0..v.naggs {
        let mut src = 0u32;
        let mut idx: c_int = 0;
        let mut jleaf: c_int = 0;
        // SAFETY: `j < v.naggs` and `leaf` is a scan leaf or -1.
        let is_patched = unsafe {
            sift_f2e_pg_patch_agg_at(pa, pb, j, &mut src, &mut idx, &mut jleaf);
            let leaf = *v.agg_leaf.add(j as usize);
            leaf_patched(v.patch_attnum_bloom, v.patch_attno, leaf)
        };
        if src != ASRC_RESIDUAL && is_patched {
            let repatchable = src == ASRC_MEAS
                && idx >= 0
                && cd.meas_kind[idx as usize] == SIFT_PMEAS_INT64
                && ((v.reads_minmax >> (idx as u32)) & 1) == 0;
            if jleaf > 0 || !repatchable {
                return false;
            }
        }
    }
    for i in 0..(v.fcol_leaves_n as usize) {
        // SAFETY: `fcol_leaves[i]` is a scan leaf.
        if unsafe { leaf_patched(v.patch_attnum_bloom, v.patch_attno, v.fcol_leaves[i]) } {
            return false;
        }
    }
    true
}

/// Repatch integer measure sums/counts for column-delta-modified rows of a granule.
///
/// # Safety
/// `pa`, `pb`, `o`, `gran`, and `dead` (when `ndead > 0`) must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_repatch_cells(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    gran: *mut c_void,
    dead: *const u16,
    ndead: c_int,
) -> bool {
    let mut v = CRepatchView::default();
    // SAFETY: extracts view from valid pointers.
    unsafe { sift_f2e_pg_repatch_view(pa, pb, o, &mut v) };
    // SAFETY: `v.cd` is valid.
    let cd = unsafe { &*v.cd };
    let nrows = v.nrows as usize;
    let mut rows = vec![0u16; nrows.max(1)];
    let mut values = vec![0i64; nrows.max(1)];
    let mut isnull = vec![false; nrows.max(1)];
    let mut want = vec![false; (v.part_ncols as usize).max(1)];
    let mut done: u32 = 0;

    for j in 0..v.naggs {
        let mut _src = 0u32;
        let mut m: c_int = 0;
        let mut _jleaf: c_int = 0;
        // SAFETY: `j < v.naggs` and `leaf` is a scan leaf or -1.
        let (leaf, is_patched) = unsafe {
            sift_f2e_pg_patch_agg_at(pa, pb, j, &mut _src, &mut m, &mut _jleaf);
            let leaf = *v.agg_leaf.add(j as usize);
            let is_patched = leaf_patched(v.patch_attnum_bloom, v.patch_attno, leaf);
            (leaf, is_patched)
        };
        if !is_patched || ((done >> (m as u32)) & 1) != 0 {
            continue;
        }
        done |= 1u32 << (m as u32);
        // SAFETY: `leaf >= 0` because `leaf_patched` returned true.
        let attno = unsafe { *v.patch_attno.add(leaf as usize) };
        let mut n: u16 = 0;
        // SAFETY: collects integer patches for `attno`.
        let ok = unsafe {
            sift_f2e_pg_patch_collect_int_meas(
                o,
                attno,
                dead,
                ndead,
                rows.as_mut_ptr(),
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
                &mut n,
            )
        };
        if !ok {
            return false;
        }
        if n == 0 {
            continue;
        }
        want.fill(false);
        for d in 0..(cd.ndims as usize) {
            let dl = cd.dim_leaf[d] as usize;
            if dl < want.len() {
                want[dl] = true;
            }
        }
        let ml = cd.meas_leaf[m as usize] as usize;
        if ml < want.len() {
            want[ml] = true;
        }
        // SAFETY: applies repatch via PG_TRY-guarded C hook.
        if !unsafe {
            sift_f2e_pg_repatch_apply(
                v.cd,
                o,
                gran,
                want.as_ptr(),
                m,
                rows.as_ptr(),
                values.as_ptr(),
                isnull.as_ptr(),
                n,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        } {
            return false;
        }
    }
    true
}
