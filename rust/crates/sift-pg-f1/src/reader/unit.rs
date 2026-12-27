//! Live C-ABI cutover for `src/col/f1/reader_unit.c`.

use crate::common::host_out;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR};
use sift_pg_base::host_result;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::abi::ws::{
    SIFT_CAGG_LOOSE, SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW,
    SIFT_CRUN_HEAD_MAX, SIFT_PAGG_CAL, SIFT_SRC_MAX_RDIMS, SiftCHeadEntC, SiftCRunC, SiftColUnitC,
    SiftSrcDictC, SiftSrcHistC, SiftSrcPresenceC, SiftSrcRollupC, SiftSrcRollupNeedC,
    SiftSrcUnitAggC, col_unit_src_presence, crun_head_info, cseg_run_heads_try, cseg_run_try,
    sift_col_unit_stored, sift_rs_col_unit_agg, sift_rs_col_unit_hist, sift_rs_col_unit_rollup,
    sift_rs_col_unit_seg_ktab, unit_net_rows_try,
};
use crate::pagg::types::{SiftCAggC, SiftCHistDimC, SiftCRollupC, SiftCRollupNeedC};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColDictC;

#[inline]
pub(crate) const fn col_f8_from_key(key: i64) -> f64 {
    let b = (key as u64) ^ (((key >> 63) as u64) >> 1);
    f64::from_bits(b)
}

#[inline]
fn src_dict_plain(d: &SiftColDictC, out: &mut SiftSrcDictC) {
    *out = SiftSrcDictC {
        id: d.id as usize as *const c_void,
        n: d.n,
        off: d.off,
        bytes: d.bytes,
        order: None,
        octx: ptr::null(),
        get: None,
        full: None,
        gctx: ptr::null(),
    };
}

unsafe fn cube_need(
    need: &SiftSrcRollupNeedC,
    col_of_leaf: *const c_int,
    with_dims: bool,
    cn: &mut SiftCRollupNeedC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        cn.ndims = if with_dims { need.ndims } else { 0 };
        for j in 0..(cn.ndims as usize) {
            let leaf = need.dim[j];
            cn.dim[j] = if col_of_leaf.is_null() {
                leaf as i16
            } else {
                *col_of_leaf.add(leaf as usize) as i16
            };
        }
        cn.nmeas = need.nmeas;
        for m in 0..(need.nmeas as usize) {
            let leaf = need.meas[m].leaf;
            cn.meas[m].leaf = if col_of_leaf.is_null() {
                leaf as i16
            } else {
                *col_of_leaf.add(leaf as usize) as i16
            };
            cn.meas[m].sums = need.meas[m].sums;
            cn.meas[m].minmax = need.meas[m].minmax;
        }
    }
}

unsafe fn hist_of(d: &SiftCHistDimC, leaf_of_col: *const c_int, h: &mut SiftSrcHistC) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *h = core::mem::zeroed();
        h.ngroups = d.ngroups;
        h.has_null = d.has_null;
        h.key = d.key;
        h.count = d.count;
        h.nmeas = d.nmeas;
        h.grain = d.leaf / SIFT_PAGG_CAL;
        for m in 0..(d.nmeas as usize) {
            let mc = c_int::from(d.meas[m]);
            let leaf = if leaf_of_col.is_null() {
                mc
            } else {
                *leaf_of_col.add(mc as usize)
            };
            h.meas[m] = leaf;
            if leaf < 0 {
                return false;
            }
            h.nn[m] = d.nn[m];
            h.sum[m] = d.sum[m].cast();
            h.sumf[m] = d.sumf[m];
            h.min[m] = d.min[m];
            h.max[m] = d.max[m];
        }
        true
    }
}

unsafe fn unit_exact(unit: *const SiftColUnitC) -> Result<bool, SiftError> {
    // SAFETY: `unit` and `exact` are valid.
    host_out(false, |output, err| unsafe {
        crate::scan::unit::sift_rs_col_unit_allvisible(unit, output, err)
    })
}

pub(crate) unsafe fn f1_unit_rows_impl(unit: *mut SiftColUnitC) -> Result<c_int, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let uref = &*unit;
        if uref.nsu > 0 {
            return Ok(uref.nrows as c_int);
        }
        let mut seg = ptr::null_mut();
        let mut u: u32 = 0;
        if !sift_col_unit_stored(unit, &mut seg, &mut u) {
            return Ok(-1);
        }
        if unit_exact(unit)? {
            return Ok(uref.nrows as c_int);
        }
        let nr = unit_net_rows_try(unit)?;
        Ok(nr)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_f1_unit_rows(
    unit: *mut SiftColUnitC,
    out: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let r = unsafe { f1_unit_rows_impl(unit)? };
    // SAFETY: `out` is valid.
    unsafe { *out = r };
    Ok(())
}

pub(crate) unsafe fn f1_unit_head_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out: *mut SiftCHeadEntC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (*unit).nsu > 0 {
            return Ok(false);
        }
        let mut seg = ptr::null_mut();
        let mut u: u32 = 0;
        if !sift_col_unit_stored(unit, &mut seg, &mut u) {
            return Ok(false);
        }
        if !unit_exact(unit)? {
            return Ok(false);
        }
        let mut r = SiftCRunC::default();
        let mut at: u64 = 0;
        let has_run = host_out(false, |output, err| {
            cseg_run_try(seg, col, u, &mut r, &mut at, output, err)
        })?;
        if !has_run {
            return Ok(false);
        }
        let (mut nlo, mut nhi) = (0u32, 0u32);
        if !crun_head_info(&r, &mut nlo, &mut nhi) {
            return Ok(false);
        }
        let avail = if desc { nhi } else { nlo };
        if avail < want {
            return Ok(false);
        }
        let mut e = [SiftCHeadEntC { key: 0, addr: 0 }; 2 * SIFT_CRUN_HEAD_MAX as usize];
        host_result!(cseg_run_heads_try(seg, at, &r, e.as_mut_ptr()))?;
        let src = if desc {
            e.as_ptr().add(nlo as usize)
        } else {
            e.as_ptr()
        };
        ptr::copy_nonoverlapping(src, out, want as usize);
        Ok(true)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_f1_unit_head(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out_ent: *mut SiftCHeadEntC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let r = unsafe { f1_unit_head_impl(unit, col, desc, want, out_ent)? };
    // SAFETY: `out` is valid.
    unsafe { *out = r };
    Ok(())
}

pub(crate) unsafe fn f1_unit_agg_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    def: &SiftColDef,
    agg: &mut SiftSrcUnitAggC,
) -> Result<bool, SiftError> {
    let mut a = SiftCAggC::default();
    let mut ok = false;
    // SAFETY: `unit`, `a`, `ok` are valid.
    unsafe { sift_rs_col_unit_agg(unit, col, &mut a, &mut ok) }?;
    if !ok {
        return Ok(false);
    }
    // SAFETY: zero-init `SiftSrcUnitAggC`.
    *agg = unsafe { core::mem::zeroed() };
    agg.nvals = i64::from(a.nvals);
    agg.nnull = i64::from(a.nnull);
    agg.has_nan = (a.zflags & u32::from(SIFT_COLZ_NAN)) != 0;
    agg.overflow = (a.zflags & u32::from(SIFT_COLZ_OVERFLOW)) != 0;
    agg.is_const = (a.zflags & u32::from(SIFT_COLZ_CONST)) != 0;
    agg.loose = (a.flags & SIFT_CAGG_LOOSE) != 0;
    agg.has_minmax = a.nnull < a.nvals
        && def.store != SIFT_COLS_STR
        && (a.zflags & u32::from(SIFT_COLZ_INLINE)) == 0;
    if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
        agg.min_f = col_f8_from_key(a.min);
        agg.max_f = col_f8_from_key(a.max);
        agg.sum_f = a.sum_f;
    } else {
        agg.min = a.min;
        agg.max = a.max;
    }
    if a.has_sums {
        agg.has_sums = (a.zflags & u32::from(SIFT_COLZ_OVERFLOW)) == 0;
        agg.sum = [a.sum.lo, a.sum.hi as u64];
        agg.sumsq = [a.sumsq.lo, a.sumsq.hi as u64];
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_unit_hist_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    def: &SiftColDef,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: &SiftSrcRollupNeedC,
    hdict: &mut SiftSrcDictC,
    h: &mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cn = SiftCRollupNeedC::default();
        cube_need(need, col_of_leaf, false, &mut cn);
        let mut d: SiftCHistDimC = core::mem::zeroed();
        let mut dict: SiftColDictC = core::mem::zeroed();
        let mut ok = false;
        sift_rs_col_unit_hist(unit, col, mcxt, &cn, &mut d, &mut dict, &mut ok)?;
        if !ok || !hist_of(&d, leaf_of_col, h) {
            return Ok(false);
        }
        if def.store == SIFT_COLS_STR {
            src_dict_plain(&dict, hdict);
            h.dict = hdict;
        }
        Ok(true)
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_unit_hist(
    unit: *const SiftColUnitC,
    col: c_int,
    def: *const SiftColDef,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    hdict: *mut SiftSrcDictC,
    h: *mut SiftSrcHistC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = f1_unit_hist_impl(
            unit,
            col,
            &*def,
            mcxt,
            col_of_leaf,
            leaf_of_col,
            &*need,
            &mut *hdict,
            &mut *h,
        )?;
        *out = r;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_unit_rollup_impl(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    rdict: *mut SiftSrcDictC,
    r: &mut SiftSrcRollupC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cn = SiftCRollupNeedC::default();
        let cn_ptr = if need.is_null() {
            ptr::null()
        } else {
            cube_need(&*need, col_of_leaf, true, &mut cn);
            &cn as *const SiftCRollupNeedC
        };
        let mut c: SiftCRollupC = core::mem::zeroed();
        let mut dict: [SiftColDictC; SIFT_SRC_MAX_RDIMS] = core::mem::zeroed();
        let mut ok = false;

        sift_rs_col_unit_rollup(unit, list, mcxt, cn_ptr, &mut c, dict.as_mut_ptr(), &mut ok)?;
        if !ok {
            return Ok(false);
        }
        *r = core::mem::zeroed();
        r.ntuples = c.ntuples;
        r.ndims = c.ndims;
        r.count = c.count;
        r.nmeas = c.nmeas;
        let map_leaf = |col: c_int| -> Option<c_int> {
            let leaf = if leaf_of_col.is_null() {
                col
            } else {
                *leaf_of_col.add(col as usize)
            };
            (leaf >= 0).then_some(leaf)
        };
        for (j, dj) in dict.iter().enumerate().take(c.ndims as usize) {
            let Some(leaf) = map_leaf(c_int::from(c.dim[j])) else {
                r.dim[j] = -1;
                return Ok(false);
            };
            r.dim[j] = leaf;
            r.key[j] = c.key[j];
            r.isnull[j] = c.isnull[j];
            if !dj.off.is_null() {
                let dst = &mut *rdict.add(j);
                src_dict_plain(dj, dst);
                r.dict[j] = dst;
            }
        }
        for m in 0..(c.nmeas as usize) {
            let Some(leaf) = map_leaf(c_int::from(c.meas[m])) else {
                r.meas[m] = -1;
                return Ok(false);
            };
            r.meas[m] = leaf;
            (r.nn[m], r.sum[m], r.sumf[m]) = (c.nn[m], c.sum[m].cast(), c.sumf[m]);
            (r.min[m], r.max[m], r.minf[m], r.maxf[m]) = (c.min[m], c.max[m], c.minf[m], c.maxf[m]);
        }
        Ok(true)
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    rdict: *mut SiftSrcDictC,
    r: *mut SiftSrcRollupC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ok = f1_unit_rollup_impl(
            unit,
            list,
            mcxt,
            col_of_leaf,
            leaf_of_col,
            need,
            rdict,
            &mut *r,
        )?;
        *out = ok;
        Ok(())
    }
}

pub(crate) unsafe fn f1_unit_presence_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
) -> Result<bool, SiftError> {
    let mut has = false;
    // SAFETY: `unit`, `mcxt`, `p`, `has` are valid.
    unsafe { col_unit_src_presence(unit, col, mcxt, p, &mut has) }?;
    Ok(has)
}

pub(crate) unsafe fn f1_seg_hist_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    leaf_of_col: *const c_int,
    h: &mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    // SAFETY: `unit`, `d` are valid.
    let d: *const SiftCHistDimC = host_out(ptr::null(), |output, err| unsafe {
        sift_rs_col_unit_seg_ktab(unit, col, output, err)
    })?;
    if d.is_null() {
        return Ok(false);
    }
    // SAFETY: `d` is non-null and valid.
    Ok(unsafe { hist_of(&*d, leaf_of_col, h) })
}
