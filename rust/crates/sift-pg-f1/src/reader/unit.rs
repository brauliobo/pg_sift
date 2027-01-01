use crate::abi::ws::{
    SIFT_CAGG_LOOSE, SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW, SIFT_CRUN_HEAD_MAX,
    SIFT_PAGG_CAL, SIFT_SRC_MAX_RDIMS, SiftCHeadEntC, SiftColUnitC, SiftSrcDictC, SiftSrcHistC, SiftSrcPresenceC,
    SiftSrcRollupC, SiftSrcRollupNeedC, SiftSrcUnitAggC, col_unit_src_presence, crun_head_info, cseg_run_heads_try,
    cseg_run_try, sift_col_unit_stored, sift_rs_col_unit_agg, sift_rs_col_unit_hist, sift_rs_col_unit_rollup,
    sift_rs_col_unit_seg_ktab,
};
use crate::pagg::types::{DecodedRollup, SiftCAggC, SiftCHistDimC, SiftCRollupNeedC};
use crate::scan::unit::unit_net_rows;
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColDictC;
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR};
use sift_host::SiftError;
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
fn cube_need(need: &SiftSrcRollupNeedC, col_of_leaf: Option<&[c_int]>, with_dims: bool, cn: &mut SiftCRollupNeedC) {
    cn.ndims = if with_dims { need.ndims } else { 0 };
    for j in 0..(cn.ndims as usize) {
        let leaf = need.dim[j];
        cn.dim[j] = col_of_leaf.map_or(leaf, |map| map[leaf as usize]) as i16;
    }
    cn.nmeas = need.nmeas;
    for m in 0..(need.nmeas as usize) {
        let leaf = need.meas[m].leaf;
        cn.meas[m].leaf = col_of_leaf.map_or(leaf, |map| map[leaf as usize]) as i16;
        cn.meas[m].sums = need.meas[m].sums;
        cn.meas[m].minmax = need.meas[m].minmax;
    }
}
fn hist_of(d: &SiftCHistDimC, leaf_of_col: Option<&[c_int]>, h: &mut SiftSrcHistC) -> bool {
    h.ngroups = d.ngroups;
    h.has_null = d.has_null;
    h.key = d.key;
    h.count = d.count;
    h.nmeas = d.nmeas;
    h.grain = d.leaf / SIFT_PAGG_CAL;
    for m in 0..(d.nmeas as usize) {
        let mc = c_int::from(d.meas[m]);
        let leaf = leaf_of_col.map_or(mc, |map| map[mc as usize]);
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
unsafe fn unit_exact(unit: &SiftColUnitC) -> Result<bool, SiftError> {
    unsafe { crate::scan::unit::sift_rs_col_unit_allvisible(unit) }
}
pub(crate) unsafe fn f1_unit_rows_impl(unit: &SiftColUnitC) -> Result<c_int, SiftError> {
    unsafe {
        let uref = unit;
        if uref.nsu > 0 {
            return Ok(uref.nrows as i32);
        }

        if sift_col_unit_stored(unit).is_none() {
            return Ok(-1);
        }
        if unit_exact(unit)? {
            return Ok(uref.nrows as i32);
        }
        Ok(unit_net_rows(unit)?)
    }
}
pub(crate) unsafe fn f1_unit_head_impl(
    unit: &SiftColUnitC,
    col: c_int,
    desc: bool,
    out: &mut [MaybeUninit<SiftCHeadEntC>],
) -> Result<bool, SiftError> {
    unsafe {
        if unit.nsu > 0 {
            return Ok(false);
        }

        let Some((seg, u)) = sift_col_unit_stored(unit) else { return Ok(false) };
        if !unit_exact(unit)? {
            return Ok(false);
        }
        let Some((r, at)) = cseg_run_try(seg, col, u)? else {
            return Ok(false);
        };
        let (mut nlo, mut nhi) = (0u32, 0u32);
        if !crun_head_info(&r, &mut nlo, &mut nhi) {
            return Ok(false);
        }
        let avail = if desc { nhi } else { nlo };
        if (avail as usize) < out.len() {
            return Ok(false);
        }
        let mut e = [SiftCHeadEntC { key: 0, addr: 0 }; 2 * SIFT_CRUN_HEAD_MAX as usize];
        cseg_run_heads_try(seg, at, &r, &mut e)?;
        let start = if desc { nlo as usize } else { 0 };
        out.write_copy_of_slice(&e[start..start + out.len()]);
        Ok(true)
    }
}
pub(crate) unsafe fn f1_unit_agg_impl(
    unit: &SiftColUnitC,
    col: c_int,
    def: &SiftColDef,
    agg: &mut MaybeUninit<SiftSrcUnitAggC>,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut a, mut ok) = (SiftCAggC::default(), false);
        sift_rs_col_unit_agg(&*unit, col, &mut a, &mut ok)?;
        if !ok {
            return Ok(false);
        }
        let agg = agg.write(FromZeros::new_zeroed());
        agg.nvals = i64::from(a.nvals);
        agg.nnull = i64::from(a.nnull);
        agg.has_nan = (a.zflags & u32::from(SIFT_COLZ_NAN)) != 0;
        agg.overflow = (a.zflags & u32::from(SIFT_COLZ_OVERFLOW)) != 0;
        agg.is_const = (a.zflags & u32::from(SIFT_COLZ_CONST)) != 0;
        agg.loose = (a.flags & SIFT_CAGG_LOOSE) != 0;
        agg.has_minmax =
            a.nnull < a.nvals && def.store != SIFT_COLS_STR && (a.zflags & u32::from(SIFT_COLZ_INLINE)) == 0;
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_unit_hist_impl(
    unit: &SiftColUnitC,
    col: c_int,
    def: &SiftColDef,
    mcxt: &HostMemCtx,
    col_of_leaf: Option<&[c_int]>,
    leaf_of_col: Option<&[c_int]>,
    need: &SiftSrcRollupNeedC,
    hdict: &mut SiftSrcDictC,
    h: &mut MaybeUninit<SiftSrcHistC>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut cn = SiftCRollupNeedC::default();
        cube_need(need, col_of_leaf, false, &mut cn);
        let mut d: SiftCHistDimC = FromZeros::new_zeroed();
        let mut dict: SiftColDictC = FromZeros::new_zeroed();
        let mut ok = false;
        sift_rs_col_unit_hist(unit, col, mcxt, Some(&cn), &mut d, Some(&mut dict), &mut ok)?;
        if !ok {
            return Ok(false);
        }
        let h = h.write(FromZeros::new_zeroed());
        if !hist_of(&d, leaf_of_col, h) {
            return Ok(false);
        }
        if def.store == SIFT_COLS_STR {
            src_dict_plain(&dict, hdict);
            h.dict = hdict;
        }
        Ok(true)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_unit_rollup_impl(
    unit: &SiftColUnitC,
    list: c_int,
    mcxt: &HostMemCtx,
    col_of_leaf: Option<&[c_int]>,
    leaf_of_col: Option<&[c_int]>,
    need: Option<&SiftSrcRollupNeedC>,
    rdict: &mut [SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    r: &mut MaybeUninit<SiftSrcRollupC>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut cn = SiftCRollupNeedC::default();
        let cn_opt = need.as_ref().map(|n| {
            cube_need(n, col_of_leaf, true, &mut cn);
            &cn
        });
        let mut c: DecodedRollup<'_> = Default::default();
        let mut dict: [SiftColDictC; SIFT_SRC_MAX_RDIMS] = FromZeros::new_zeroed();
        let mut ok = false;
        sift_rs_col_unit_rollup(&*unit, list, &*mcxt.as_ptr(), cn_opt, &mut c, &mut dict, &mut ok)?;
        if !ok {
            return Ok(false);
        }
        let r = r.write(FromZeros::new_zeroed());
        r.ntuples = c.ntuples;
        r.ndims = c.ndims;
        r.count = c.count.as_mut_ptr();
        r.nmeas = c.nmeas;
        let map_leaf = |col: c_int| -> Option<c_int> {
            let leaf = leaf_of_col.map_or(col, |map| map[col as usize]);
            (leaf >= 0).then_some(leaf)
        };
        for (j, dj) in dict.iter().enumerate().take(c.ndims as usize) {
            let Some(leaf) = map_leaf(c_int::from(c.dim[j])) else {
                r.dim[j] = -1;
                return Ok(false);
            };
            r.dim[j] = leaf;
            r.key[j] = c.key[j].take().map_or(core::ptr::null(), |s| s.as_ptr());
            r.isnull[j] = c.isnull[j].take().map_or(core::ptr::null(), |s| s.as_ptr());
            if !dj.off.is_null() {
                let dst = &mut rdict[j];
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
            (r.nn[m], r.sum[m], r.sumf[m]) = (
                c.nn[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr),
                c.sum[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr).cast(),
                c.sumf[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr),
            );
            (r.min[m], r.max[m], r.minf[m], r.maxf[m]) = (
                c.min[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr),
                c.max[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr),
                c.minf[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr),
                c.maxf[m].take().map_or(core::ptr::null_mut(), <[_]>::as_mut_ptr),
            );
        }
        Ok(true)
    }
}
pub(crate) unsafe fn f1_unit_presence_impl(
    unit: &SiftColUnitC,
    col: c_int,
    mcxt: &HostMemCtx,
    p: &mut MaybeUninit<SiftSrcPresenceC>,
) -> Result<bool, SiftError> {
    let mut has = false;
    unsafe { col_unit_src_presence(unit, col, mcxt, p.write(SiftSrcPresenceC::default()), &mut has) }?;
    Ok(has)
}
pub(crate) unsafe fn f1_seg_hist_impl(
    unit: &SiftColUnitC,
    col: c_int,
    leaf_of_col: Option<&[c_int]>,
    h: &mut MaybeUninit<SiftSrcHistC>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(d) = sift_rs_col_unit_seg_ktab(unit, col)? else { return Ok(false) };
        Ok(hist_of(d, leaf_of_col, h.write(FromZeros::new_zeroed())))
    }
}
