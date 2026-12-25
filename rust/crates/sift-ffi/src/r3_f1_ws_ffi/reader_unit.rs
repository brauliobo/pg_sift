//! Live C-ABI cutover for `src/col/f1/reader_unit.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_STR;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::am_table_ffi::f1_dict::SiftColDictC;
use crate::ffi_guard;
use crate::flip2_f1::pagg_types::{SiftCAggC, SiftCHistDimC, SiftCRollupC, SiftCRollupNeedC};
use crate::r3_f1_ws_ffi::abi::{
    SIFT_CAGG_LOOSE, SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW,
    SIFT_CRUN_HEAD_MAX, SIFT_PAGG_CAL, SIFT_SRC_MAX_RDIMS, SiftCHeadEntC, SiftCRunC, SiftColUnitC,
    SiftSrcDictC, SiftSrcHistC, SiftSrcPresenceC, SiftSrcRollupC, SiftSrcRollupNeedC,
    SiftSrcUnitAggC, r3_a_crun_head_info, r3_a_cseg_run_heads_try, r3_a_cseg_run_try,
    r3_a_unit_agg_try, r3_a_unit_exact_try, r3_a_unit_hist_try, r3_a_unit_net_rows_try,
    r3_a_unit_presence_try, r3_a_unit_rollup_try, r3_a_unit_seg_ktab_try, r3_a_unit_stored,
};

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
    cn.ndims = if with_dims { need.ndims } else { 0 };
    for j in 0..(cn.ndims as usize) {
        let leaf = need.dim[j];
        // SAFETY: when non-null, `col_of_leaf` maps `leaf`.
        cn.dim[j] = if col_of_leaf.is_null() {
            leaf as i16
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { *col_of_leaf.add(leaf as usize) as i16 }
        };
    }
    cn.nmeas = need.nmeas;
    for m in 0..(need.nmeas as usize) {
        let leaf = need.meas[m].leaf;
        // SAFETY: when non-null, `col_of_leaf` maps `leaf`.
        cn.meas[m].leaf = if col_of_leaf.is_null() {
            leaf as i16
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { *col_of_leaf.add(leaf as usize) as i16 }
        };
        cn.meas[m].sums = need.meas[m].sums;
        cn.meas[m].minmax = need.meas[m].minmax;
    }
}

unsafe fn hist_of(d: &SiftCHistDimC, leaf_of_col: *const c_int, h: &mut SiftSrcHistC) -> bool {
    // SAFETY: zero-init `SiftSrcHistC`.
    *h = unsafe { core::mem::zeroed() };
    h.ngroups = d.ngroups;
    h.has_null = d.has_null;
    h.key = d.key;
    h.count = d.count;
    h.nmeas = d.nmeas;
    h.grain = d.leaf / SIFT_PAGG_CAL;
    for m in 0..(d.nmeas as usize) {
        let mc = c_int::from(d.meas[m]);
        // SAFETY: when non-null, `leaf_of_col` maps `mc`.
        let leaf = if leaf_of_col.is_null() {
            mc
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { *leaf_of_col.add(mc as usize) }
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

unsafe fn unit_exact(unit: *const SiftColUnitC) -> Result<bool, SiftError> {
    let mut exact = false;
    // SAFETY: `unit` and `exact` are valid.
    host_try(|eb| unsafe { r3_a_unit_exact_try(unit, &mut exact, eb) })?;
    Ok(exact)
}

pub(crate) unsafe fn f1_unit_rows_impl(unit: *mut SiftColUnitC) -> Result<c_int, SiftError> {
    // SAFETY: `unit` is valid.
    let uref = unsafe { &*unit };
    if uref.nsu > 0 {
        return Ok(uref.nrows as c_int);
    }
    let mut seg = ptr::null_mut();
    let mut u: u32 = 0;
    // SAFETY: `unit`, `seg`, `u` are valid.
    if !unsafe { r3_a_unit_stored(unit, &mut seg, &mut u) } {
        return Ok(-1);
    }
    // SAFETY: `unit` is valid.
    if unsafe { unit_exact(unit)? } {
        return Ok(uref.nrows as c_int);
    }
    let mut nr: c_int = -1;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `nr`, `eb` are valid.
        unsafe { r3_a_unit_net_rows_try(unit, &mut nr, eb) }
    })?;
    Ok(nr)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unit_rows(
    unit: *mut SiftColUnitC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { f1_unit_rows_impl(unit)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

pub(crate) unsafe fn f1_unit_head_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out: *mut SiftCHeadEntC,
) -> Result<bool, SiftError> {
    // SAFETY: `unit` is valid.
    if unsafe { (*unit).nsu } > 0 {
        return Ok(false);
    }
    let mut seg = ptr::null_mut();
    let mut u: u32 = 0;
    // SAFETY: `unit`, `seg`, `u` are valid.
    if !unsafe { r3_a_unit_stored(unit, &mut seg, &mut u) } {
        return Ok(false);
    }
    // SAFETY: `unit` is valid.
    if !unsafe { unit_exact(unit)? } {
        return Ok(false);
    }
    let mut r = SiftCRunC { raw: [0; 20] };
    let mut at: u64 = 0;
    let mut has_run = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `seg`, `r`, `at`, `has_run`, `eb` are valid.
        unsafe { r3_a_cseg_run_try(seg, col, u, &mut r, &mut at, &mut has_run, eb) }
    })?;
    if !has_run {
        return Ok(false);
    }
    let (mut nlo, mut nhi) = (0u32, 0u32);
    // SAFETY: `r`, `nlo`, `nhi` are valid.
    if !unsafe { r3_a_crun_head_info(&r, &mut nlo, &mut nhi) } {
        return Ok(false);
    }
    let avail = if desc { nhi } else { nlo };
    if avail < want {
        return Ok(false);
    }
    let mut e = [SiftCHeadEntC { key: 0, addr: 0 }; 2 * SIFT_CRUN_HEAD_MAX];
    crate::guard::host_try(|eb| {
        // SAFETY: `seg`, `r`, `e`, `eb` are valid.
        unsafe { r3_a_cseg_run_heads_try(seg, at, &r, e.as_mut_ptr(), eb) }
    })?;
    let src = if desc {
        // SAFETY: `nlo <= SIFT_CRUN_HEAD_MAX` and `nlo + want <= 2 * SIFT_CRUN_HEAD_MAX`.
        unsafe { e.as_ptr().add(nlo as usize) }
    } else {
        e.as_ptr()
    };
    // SAFETY: `out` has room for `want` entries.
    unsafe { ptr::copy_nonoverlapping(src, out, want as usize) };
    Ok(true)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unit_head(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out_ent: *mut SiftCHeadEntC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { f1_unit_head_impl(unit, col, desc, want, out_ent)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

pub(crate) unsafe fn f1_unit_agg_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    def: &SiftColDef,
    agg: &mut SiftSrcUnitAggC,
) -> Result<bool, SiftError> {
    let mut a = SiftCAggC::default();
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `a`, `ok`, `eb` are valid.
        unsafe { r3_a_unit_agg_try(unit, col, &mut a, &mut ok, eb) }
    })?;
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

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unit_agg(
    unit: *const SiftColUnitC,
    col: c_int,
    def: *const SiftColDef,
    agg: *mut SiftSrcUnitAggC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { f1_unit_agg_impl(unit, col, &*def, &mut *agg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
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
    let mut cn = SiftCRollupNeedC::default();
    // SAFETY: `col_of_leaf` is null or maps leaves in `need`.
    unsafe { cube_need(need, col_of_leaf, false, &mut cn) };
    // SAFETY: zero-init C output structs.
    let mut d: SiftCHistDimC = unsafe { core::mem::zeroed() };
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    let mut dict: SiftColDictC = unsafe { core::mem::zeroed() };
    let mut ok = false;
    // SAFETY: `unit`, `mcxt`, `cn`, `d`, `dict`, `ok`, `eb` are valid.
    host_try(|eb| unsafe {
        r3_a_unit_hist_try(unit, col, mcxt, &cn, &mut d, &mut dict, &mut ok, eb)
    })?;
    // SAFETY: `leaf_of_col` is null or maps columns in `d`.
    if !ok || !unsafe { hist_of(&d, leaf_of_col, h) } {
        return Ok(false);
    }
    if def.store == SIFT_COLS_STR {
        src_dict_plain(&dict, hdict);
        h.dict = hdict;
    }
    Ok(true)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unit_hist(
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe {
            f1_unit_hist_impl(
                unit,
                col,
                &*def,
                mcxt,
                col_of_leaf,
                leaf_of_col,
                &*need,
                &mut *hdict,
                &mut *h,
            )?
        };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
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
    let mut cn = SiftCRollupNeedC::default();
    let cn_ptr = if need.is_null() {
        ptr::null()
    } else {
        // SAFETY: `need` and `col_of_leaf` are valid.
        unsafe { cube_need(&*need, col_of_leaf, true, &mut cn) };
        &cn as *const SiftCRollupNeedC
    };
    // SAFETY: zero-init C output structs.
    let mut c: SiftCRollupC = unsafe { core::mem::zeroed() };
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    let mut dict: [SiftColDictC; SIFT_SRC_MAX_RDIMS] = unsafe { core::mem::zeroed() };
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `mcxt`, `cn_ptr`, `c`, `dict`, `ok`, `eb` are valid.
        unsafe {
            r3_a_unit_rollup_try(
                unit,
                list,
                mcxt,
                cn_ptr,
                &mut c,
                dict.as_mut_ptr(),
                &mut ok,
                eb,
            )
        }
    })?;
    if !ok {
        return Ok(false);
    }
    // SAFETY: zero-init `SiftSrcRollupC`.
    *r = unsafe { core::mem::zeroed() };
    r.ntuples = c.ntuples;
    r.ndims = c.ndims;
    r.count = c.count;
    r.nmeas = c.nmeas;
    let map_leaf = |col: c_int| -> Option<c_int> {
        let leaf = if leaf_of_col.is_null() {
            col
        } else {
            // SAFETY: when non-null, `leaf_of_col` maps `col`.
            unsafe { *leaf_of_col.add(col as usize) }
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
            // SAFETY: `rdict` has room for `SIFT_SRC_MAX_RDIMS` entries.
            unsafe {
                let dst = &mut *rdict.add(j);
                src_dict_plain(dj, dst);
                r.dict[j] = dst;
            }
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

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    rdict: *mut SiftSrcDictC,
    r: *mut SiftSrcRollupC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let ok = unsafe {
            f1_unit_rollup_impl(
                unit,
                list,
                mcxt,
                col_of_leaf,
                leaf_of_col,
                need,
                rdict,
                &mut *r,
            )?
        };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

pub(crate) unsafe fn f1_unit_presence_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
) -> Result<bool, SiftError> {
    let mut has = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `mcxt`, `p`, `has`, `eb` are valid.
        unsafe { r3_a_unit_presence_try(unit, col, mcxt, p, &mut has, eb) }
    })?;
    Ok(has)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unit_presence(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let has = unsafe { f1_unit_presence_impl(unit, col, mcxt, p)? };
        // SAFETY: `out` is valid.
        unsafe { *out = has };
        Ok(())
    })
}

pub(crate) unsafe fn f1_seg_hist_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    leaf_of_col: *const c_int,
    h: &mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    let mut d: *const SiftCHistDimC = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `d`, `eb` are valid.
        unsafe { r3_a_unit_seg_ktab_try(unit, col, &mut d, eb) }
    })?;
    if d.is_null() {
        return Ok(false);
    }
    // SAFETY: `d` is non-null and valid.
    Ok(unsafe { hist_of(&*d, leaf_of_col, h) })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_seg_hist(
    unit: *const SiftColUnitC,
    col: c_int,
    leaf_of_col: *const c_int,
    h: *mut SiftSrcHistC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let ok = unsafe { f1_seg_hist_impl(unit, col, leaf_of_col, &mut *h)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}
