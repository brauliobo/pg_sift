use crate::f2::consts::{SIFT_COV_REFOLD, SIFT_GONE_ABORT, SIFT_GONE_NONE, SIFT_GONE_ROWS};
use crate::f2::cube::abi::{
    SIFT_L1_REL_OFF, SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_SCOPE_DELTA_GRAN_MAX,
    SIFT_SCOPE_DELTA_GRAN_PCT, SIFT_SCOPE_DELTA_NODE_MAX, SIFT_SCOPE_DELTA_ROOT_MAX, SIFT_SCOPE_INLINE_SCAN,
    SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PATCH_MEMBERS, SIFT_SCOPE_PURE_GRANULE, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NULL_FILTERED, SIFT_SUB_BOUNDS, SIFT_SUB_DSETS, SIFT_SUB_FLOAT, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDeltaStatsC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeQueryNeedsC,
    SiftScopeShapeC, SiftScopeSpanC, sift_f2a_derived_classify_leaf_full, sift_f2a_scope_excl_cube_mask,
    sift_f2a_scope_key_cube_mask, sift_f2a_scope_node_cube_needs, sift_f2a_scope_slice_cube_needs,
};
use crate::f2::cube::common::SIFT_COV_DIRECT;
use crate::f2::cube::cube::{
    CubeGuard, scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner, sift_rs_f2a_scube_sub_tracked,
    sift_scube_copy, sift_scube_free, sift_smonth_find, sift_smonth_free,
};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_l1_excl_read, sift_rs_f2a_scube_merge_leaves, sift_scope_month_end, sift_scope_month_start,
    sift_sday_free,
};
use crate::f2::cube::object::{
    sift_rs_f2a_scope_gidx_part, sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_root_ordinal,
};
use crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_months;
use crate::f2::cube::topk::{
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_granules, sift_rs_f2a_scope_monthmap_nmonths,
};
use crate::f2::cube::{palloc, pfree};
use crate::scope::store::entity::{RowsAsked, ScopeEntity};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
#[derive(Copy, Clone, Eq, PartialEq)]
enum RowMode {
    Dead,
    Live,
    All,
}
#[inline]
pub(crate) const fn need_all_mask() -> SiftScopeNeedMaskC {
    SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC { w: [u64::MAX, u64::MAX] },
        dim_mask: u32::MAX,
        map_mask: SiftMeasMaskC { w: [u64::MAX, u64::MAX] },
        rollup_mask: u16::MAX,
        dset_mask: u8::MAX,
        distinct: true,
        dim_bins: true,
    }
}
#[inline]
pub(crate) fn query_need_mask(q: &SiftScopeQueryNeedsC) -> SiftScopeNeedMaskC {
    let mut n = if q.has_need { q.need } else { need_all_mask() };
    if !q.distinct {
        n.distinct = false;
        n.dset_mask = 0;
    } else if n.dset_mask == 0 {
        n.dset_mask = u8::MAX;
    }
    if !q.dim_bins {
        n.dim_bins = false;
    }
    n
}
unsafe fn read_slice_cube_opt(
    m: &SiftScopeMetaC,
    slice_id: u32,
    q: &SiftScopeQueryNeedsC,
) -> Result<Option<CubeGuard>, sift_host::SiftError> {
    unsafe {
        crate::f2::cube::read_init_opt(|out, ok| {
            sift_f2a_scope_slice_cube_needs(m, slice_id, q.distinct, q.dim_bins, out, &mut *ok)
        })
        .map(|cube| cube.map(CubeGuard))
    }
}
#[inline]
fn l1_can_serve(m: &SiftScopeMetaC, q: &SiftScopeQueryNeedsC) -> bool {
    if (m.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 {
        return true;
    }

    let qr = q;
    !qr.distinct && qr.has_need && qr.need.dim_mask == 0
}
#[inline]
pub(crate) fn span_month(month: i32) -> SiftScopeSpanC {
    if month == SIFT_SCOPE_NO_MONTH {
        SiftScopeSpanC { all: true, hi_open: true, lo: i64::MIN, hi: 0 }
    } else {
        let end = sift_scope_month_end(month);
        SiftScopeSpanC { all: false, hi_open: end == i64::MAX, lo: sift_scope_month_start(month), hi: end }
    }
}
#[inline]
fn sub_ok(mask: u32, q: &SiftScopeQueryNeedsC) -> bool {
    !((q.minmax && (mask & SIFT_SUB_BOUNDS) != 0)
        || (q.distinct && (mask & SIFT_SUB_DSETS) != 0)
        || (mask & SIFT_SUB_FLOAT) != 0)
}
#[inline]
fn heavy_granule(ndead: u32, nrows: u32) -> bool {
    ndead > SIFT_SCOPE_DELTA_GRAN_MAX || u64::from(ndead) * 100 > u64::from(nrows) * SIFT_SCOPE_DELTA_GRAN_PCT
}
#[inline]
fn ref_sliced(id: u32) -> bool {
    id < SIFT_SCOPE_INLINE_SCAN
}
unsafe fn fold_gran_cube(dst: &mut SiftScopeCubeAccC, src: &SiftScopeCubeAccC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dsh = dst.shape;
        if dsh.ndims == 0 && dsh.nrollups == 0 && dsh.ndsets == 0 {
            sift_rs_f2a_scube_merge_leaves(dst, src)
        } else {
            scube_merge_inner(dst, src)
        }
    }
}
unsafe fn rows_cube(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    mode: RowMode,
    shape: SiftScopeShapeC,
) -> Result<CubeGuard, sift_host::SiftError> {
    unsafe {
        let mut cube = CubeGuard::default();
        let out = &mut cube.0;
        let (mr, month) = (m, q.month);
        let impure = gref.slice_id != SIFT_SCOPE_PURE_GRANULE;
        let (rows, dead) = if mode == RowMode::Dead {
            (e.dead_rows(gref.global_granule_idx)?, ptr::null())
        } else {
            let filtered = (mr.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
            let need = q.has_need.then_some(q.need);
            e.granule_rows(
                gref.global_granule_idx,
                RowsAsked { filter: filtered && !q.unfiltered_excl, need, span: None },
            )?
        };
        scube_init_inner(out, shape)?;
        let slot_cut = mr.map_meas.slot_cut.as_ptr();
        let rb = rows.as_rows();
        for i in 0..rb.n {
            let idx = i as usize;
            if !rb.excluded.is_null() {
                if sift_pg_base::guard::opt_slice(rb.excluded, rb.n as usize)[idx] != 0 {
                    continue;
                }
            }
            if mode == RowMode::Live && !dead.is_null() {
                if sift_pg_base::guard::opt_slice(dead, rb.n as usize)[idx] != 0 {
                    continue;
                }
            }
            if month != SIFT_SCOPE_NO_MONTH {
                if rb.time.is_null() {
                    continue;
                }
                if !rb.time_null.is_null() {
                    if sift_pg_base::guard::opt_slice(rb.time_null, rb.n as usize)[idx] != 0 {
                        continue;
                    }
                }
                if scope_month_of(sift_pg_base::guard::opt_slice(rb.time, rb.n as usize)[idx]) != month {
                    continue;
                }
            }
            if impure {
                if !rb.member_null.is_null() {
                    if sift_pg_base::guard::opt_slice(rb.member_null, rb.n as usize)[idx] != 0 {
                        continue;
                    }
                }
                let mem = sift_pg_base::guard::opt_slice(rb.member, rb.n as usize)[idx];
                if !e.owns(mem, r.scope_key).inspect_err(|_| sift_scube_free(out))? {
                    continue;
                }
            }
            scube_add_row_inner(out, rb, i, slot_cut)?;
        }
        Ok(cube)
    }
}
pub unsafe fn sift_rs_f2a_scope_cube_take_out(
    acc: *mut SiftScopeCubeAccC,
    sub: *const SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let qr = &*q;
        let need = query_need_mask(qr);
        let mut loss = crate::f2::cube::abi::SiftScopeSubLossC::default();
        let mut mask = 0u32;
        sift_rs_f2a_scube_sub_tracked(acc, sub, need, &mut loss, &mut mask)?;
        *ok_out = sub_ok(mask, qr);
        Ok(())
    }
}
unsafe fn granule_gross(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    shape: SiftScopeShapeC,
) -> Result<CubeGuard, sift_host::SiftError> {
    unsafe {
        let mut cube = CubeGuard::default();
        let out = &mut cube.0;
        let month = q.month;
        if gref.slice_id == SIFT_SCOPE_PURE_GRANULE {
            scube_init_inner(out, shape)?;
            let whole = e.granule_cube(gref.global_granule_idx, month).inspect_err(|_| sift_scube_free(out))?;
            if let Some(mut c) = whole {
                let st = fold_gran_cube(out, &c);
                sift_scube_free(&raw mut c);
                if !st.is_ok() {
                    sift_scube_free(out);
                    return st.map(|()| cube);
                }
            }
            return Ok(cube);
        }
        if month == SIFT_SCOPE_NO_MONTH && ref_sliced(gref.slice_id) && !q.unfiltered_excl {
            let slice_opt = read_slice_cube_opt(m, gref.slice_id, q)?;
            if let Some(c) = slice_opt {
                let csh = c.0.shape;
                if shape.ndims == 0
                    && shape.nrollups == 0
                    && shape.ndsets == 0
                    && (csh.ndims > 0 || csh.nrollups > 0 || csh.ndsets > 0)
                {
                    scube_init_inner(out, shape)?;
                    sift_rs_f2a_scube_merge_leaves(out, &c.0)?;
                    return Ok(cube);
                }
                return Ok(c);
            }
        }
        rows_cube(m, r, gref, q, e, RowMode::All, shape)
    }
}
unsafe fn replace_granule(
    acc: &mut SiftScopeCubeAccC,
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    st_out: &mut SiftScopeDeltaStatsC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let shape = acc.shape;
        let gross = granule_gross(m, r, gref, q, e, shape)?;
        let live = rows_cube(m, r, gref, q, e, RowMode::Live, shape)?;
        let mut work = CubeGuard::default();
        sift_scube_copy(&mut work.0, acc)?;
        let mut ok = false;
        sift_rs_f2a_scope_cube_take_out(&mut work.0, &gross.0, q, &mut ok)?;
        if ok {
            scube_merge_inner(&mut work.0, &live.0)?;
            core::mem::swap(acc, &mut work.0);
        }
        st_out.surgical += 1;
        Ok(ok)
    }
}
unsafe fn apply_dead(
    acc: &mut SiftScopeCubeAccC,
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    ndead: u32,
    nrows: u32,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    st_out: &mut SiftScopeDeltaStatsC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let cov = sift_f2a_derived_classify_leaf_full(true, true, ndead > 0, true, !heavy_granule(ndead, nrows));
        if cov == SIFT_COV_DIRECT {
            return Ok(true);
        }
        if cov == SIFT_COV_REFOLD {
            return replace_granule(acc, m, r, gref, q, e, st_out);
        }
        let dead = rows_cube(m, r, gref, q, e, RowMode::Dead, acc.shape)?;
        let mut ok = true;
        if dead.0.row_count > 0 {
            sift_rs_f2a_scope_cube_take_out(acc, &dead.0, q, &mut ok)?;
        }
        st_out.subtracted += 1;
        Ok(ok)
    }
}
unsafe fn granule_contribution(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    gref: &SiftScopeGranRefC,
    ndead: u32,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    shape: SiftScopeShapeC,
    acc: &mut SiftScopeCubeAccC,
    st_out: &mut SiftScopeDeltaStatsC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let month = q.month;
        let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
        if ndead == 0 && pure {
            let Some(mut c) = e.granule_cube(gref.global_granule_idx, month)? else { return Ok(()) };
            let st = fold_gran_cube(acc, &c);
            sift_scube_free(&raw mut c);
            return st;
        }
        if ndead == 0 && ref_sliced(gref.slice_id) && !q.unfiltered_excl {
            let slice_opt = read_slice_cube_opt(m, gref.slice_id, q)?;
            if let Some(c) = slice_opt {
                if month == SIFT_SCOPE_NO_MONTH {
                    return fold_gran_cube(acc, &c.0);
                }
                if !c.0.has_time {
                    return Ok(());
                }
                let lo_m = scope_month_of(c.0.time_min);
                let hi_m = scope_month_of(c.0.time_max);
                if hi_m < month || lo_m > month {
                    return Ok(());
                }
                if lo_m == month
                    && hi_m == month
                    && (r.flags & SIFT_L2_NULL_TIME_KNOWN) != 0
                    && (r.flags & SIFT_L2_HAS_NULL_TIME) == 0
                {
                    return fold_gran_cube(acc, &c.0);
                }
            }
        }
        let c = rows_cube(m, r, gref, q, e, RowMode::Live, shape)?;
        st_out.granule_scans += 1;
        scube_merge_inner(acc, &c.0)
    }
}
pub(crate) mod live;
pub(crate) mod patch;
pub use live::*;
pub use patch::*;
