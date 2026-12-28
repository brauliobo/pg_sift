use crate::abi::ws::{
    SIFT_CAGG_LOOSE, SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW,
    SIFT_CRUN_HEAD_MAX, SIFT_PAGG_CAL, SIFT_SRC_MAX_RDIMS, SiftCHeadEntC, SiftCRunC, SiftColUnitC,
    SiftSrcDictC, SiftSrcHistC, SiftSrcPresenceC, SiftSrcRollupC, SiftSrcRollupNeedC,
    SiftSrcUnitAggC, col_unit_src_presence, crun_head_info, cseg_run_heads_try, cseg_run_try,
    sift_col_unit_stored, sift_rs_col_unit_agg, sift_rs_col_unit_hist, sift_rs_col_unit_rollup,
    sift_rs_col_unit_seg_ktab, unit_net_rows_try,
};
use crate::common::host_out;
use crate::pagg::types::{SiftCAggC, SiftCHistDimC, SiftCRollupC, SiftCRollupNeedC};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColDictC;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) const fn col_f8_from_key(key: i64) -> f64 {
    let b = (key as u64) ^ (((key >> 63) as u64) >> 1);
    f64::from_bits(b)
}
#[inline]
fn src_dict_plain(d: &SiftColDictC, out: &mut SiftSrcDictC) {
    *out = SiftSrcDictC {
        id: core::ptr::with_exposed_provenance(d.id as usize),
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
    unsafe {
        *h = FromZeros::new_zeroed();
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
    host_out(false, |output, err| unsafe {
        crate::scan::unit::sift_rs_col_unit_allvisible(unit, output, err)
    })
}
pub(crate) unsafe fn f1_unit_rows_impl(unit: *mut SiftColUnitC) -> Result<c_int, SiftError> {
    unsafe {
        let uref = &*unit;
        if uref.nsu > 0 {
            return Ok(uref.nrows as i32);
        }
        let (mut seg, mut u) = (ptr::null_mut(), 0u32);
        if !sift_col_unit_stored(unit, &mut seg, &mut u) {
            return Ok(-1);
        }
        if unit_exact(unit)? {
            return Ok(uref.nrows as i32);
        }
        Ok(unit_net_rows_try(unit)?)
    }
}
pub unsafe fn sift_rs_f1_unit_rows(
    unit: *mut SiftColUnitC,
    out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let r = f1_unit_rows_impl(unit)?;
        *out = r;
        Ok(())
    }
}
pub(crate) unsafe fn f1_unit_head_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out: *mut SiftCHeadEntC,
) -> Result<bool, SiftError> {
    unsafe {
        if (*unit).nsu > 0 {
            return Ok(false);
        }
        let (mut seg, mut u) = (ptr::null_mut(), 0u32);
        if !sift_col_unit_stored(unit, &mut seg, &mut u) || !unit_exact(unit)? {
            return Ok(false);
        }
        let (mut r, mut at) = (SiftCRunC::default(), 0u64);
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
pub unsafe fn sift_rs_f1_unit_head(
    unit: *const SiftColUnitC,
    col: c_int,
    desc: bool,
    want: u32,
    out_ent: *mut SiftCHeadEntC,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = f1_unit_head_impl(unit, col, desc, want, out_ent)?;
        *out = r;
        Ok(())
    }
}
pub(crate) unsafe fn f1_unit_agg_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    def: &SiftColDef,
    agg: &mut SiftSrcUnitAggC,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut a, mut ok) = (SiftCAggC::default(), false);
        (sift_rs_col_unit_agg(unit, col, &mut a, &mut ok))?;
        if !ok {
            return Ok(false);
        }
        *agg = FromZeros::new_zeroed();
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
}
pub(crate) struct F1UnitHistImplArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) unit: *const SiftColUnitC,
    pub(crate) col: c_int,
    pub(crate) def: &'a0 SiftColDef,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) col_of_leaf: *const c_int,
    pub(crate) leaf_of_col: *const c_int,
    pub(crate) need: &'a1 SiftSrcRollupNeedC,
    pub(crate) hdict: &'a2 mut SiftSrcDictC,
    pub(crate) h: &'a3 mut SiftSrcHistC,
}
pub(crate) unsafe fn f1_unit_hist_impl(
    F1UnitHistImplArgs {
        unit,
        col,
        def,
        mcxt,
        col_of_leaf,
        leaf_of_col,
        need,
        hdict,
        h,
    }: F1UnitHistImplArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut cn = SiftCRollupNeedC::default();
        cube_need(need, col_of_leaf, false, &mut cn);
        let mut d: SiftCHistDimC = FromZeros::new_zeroed();
        let mut dict: SiftColDictC = FromZeros::new_zeroed();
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
pub(crate) struct SiftRsF1UnitHistArgs {
    pub(crate) unit: *const SiftColUnitC,
    pub(crate) col: c_int,
    pub(crate) def: *const SiftColDef,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) col_of_leaf: *const c_int,
    pub(crate) leaf_of_col: *const c_int,
    pub(crate) need: *const SiftSrcRollupNeedC,
    pub(crate) hdict: *mut SiftSrcDictC,
    pub(crate) h: *mut SiftSrcHistC,
    pub(crate) out: *mut bool,
}
pub(crate) unsafe fn sift_rs_f1_unit_hist(
    SiftRsF1UnitHistArgs {
        unit,
        col,
        def,
        mcxt,
        col_of_leaf,
        leaf_of_col,
        need,
        hdict,
        h,
        out,
    }: SiftRsF1UnitHistArgs,
) -> Result<(), SiftError> {
    unsafe {
        let r = f1_unit_hist_impl(F1UnitHistImplArgs {
            unit,
            col,
            def: &*def,
            mcxt,
            col_of_leaf,
            leaf_of_col,
            need: &*need,
            hdict: &mut *hdict,
            h: &mut *h,
        })?;
        *out = r;
        Ok(())
    }
}
pub(crate) struct F1UnitRollupImplArgs<'a0> {
    pub(crate) unit: *const SiftColUnitC,
    pub(crate) list: c_int,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) col_of_leaf: *const c_int,
    pub(crate) leaf_of_col: *const c_int,
    pub(crate) need: *const SiftSrcRollupNeedC,
    pub(crate) rdict: *mut SiftSrcDictC,
    pub(crate) r: &'a0 mut SiftSrcRollupC,
}
pub(crate) unsafe fn f1_unit_rollup_impl(
    F1UnitRollupImplArgs {
        unit,
        list,
        mcxt,
        col_of_leaf,
        leaf_of_col,
        need,
        rdict,
        r,
    }: F1UnitRollupImplArgs<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut cn = SiftCRollupNeedC::default();
        let cn_ptr = if need.is_null() {
            ptr::null()
        } else {
            cube_need(&*need, col_of_leaf, true, &mut cn);
            &cn as *const SiftCRollupNeedC
        };
        let mut c: SiftCRollupC = FromZeros::new_zeroed();
        let mut dict: [SiftColDictC; SIFT_SRC_MAX_RDIMS] = FromZeros::new_zeroed();
        let mut ok = false;
        sift_rs_col_unit_rollup(unit, list, mcxt, cn_ptr, &mut c, dict.as_mut_ptr(), &mut ok)?;
        if !ok {
            return Ok(false);
        }
        *r = FromZeros::new_zeroed();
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
pub(crate) struct SiftRsF1UnitRollupArgs {
    pub(crate) rdict: *mut SiftSrcDictC,
    pub(crate) r: *mut SiftSrcRollupC,
    pub(crate) out: *mut bool,
}
pub(crate) unsafe fn sift_rs_f1_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    col_of_leaf: *const c_int,
    leaf_of_col: *const c_int,
    need: *const SiftSrcRollupNeedC,
    SiftRsF1UnitRollupArgs { rdict, r, out }: SiftRsF1UnitRollupArgs,
) -> Result<(), SiftError> {
    unsafe {
        let ok = f1_unit_rollup_impl(F1UnitRollupImplArgs {
            unit,
            list,
            mcxt,
            col_of_leaf,
            leaf_of_col,
            need,
            rdict,
            r: &mut *r,
        })?;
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
    unsafe { col_unit_src_presence(unit, col, mcxt, p, &mut has) }?;
    Ok(has)
}
pub(crate) unsafe fn f1_seg_hist_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    leaf_of_col: *const c_int,
    h: &mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    unsafe {
        let d: *const SiftCHistDimC = host_out(ptr::null(), |output, err| {
            sift_rs_col_unit_seg_ktab(unit, col, output, err)
        })?;
        if d.is_null() {
            return Ok(false);
        }
        Ok(hist_of(&*d, leaf_of_col, h))
    }
}
