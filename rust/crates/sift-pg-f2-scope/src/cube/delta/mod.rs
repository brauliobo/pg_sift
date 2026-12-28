use crate::f2::consts::{SIFT_COV_REFOLD, SIFT_GONE_ABORT, SIFT_GONE_NONE, SIFT_GONE_ROWS};
use crate::f2::cube::abi::{
    SIFT_L1_REL_OFF, SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN, SIFT_SCOPE_DELTA_GRAN_MAX,
    SIFT_SCOPE_DELTA_GRAN_PCT, SIFT_SCOPE_DELTA_NODE_MAX, SIFT_SCOPE_DELTA_ROOT_MAX,
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PATCH_MEMBERS, SIFT_SCOPE_PURE_GRANULE,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NULL_FILTERED, SIFT_SUB_BOUNDS,
    SIFT_SUB_DSETS, SIFT_SUB_FLOAT, SiftF2aScopeNodeCubeNeedsArgs, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDeltaStatsC, SiftScopeDictMapC,
    SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC,
    SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeQueryNeedsC, SiftScopeRowsFullC,
    SiftScopeShapeC, SiftScopeSpanC, sift_f2a_bytes_view, sift_f2a_derived_classify_leaf_full,
    sift_f2a_ent_added_cube, sift_f2a_ent_added_months, sift_f2a_ent_any_dirty,
    sift_f2a_ent_dead_count, sift_f2a_ent_dead_rows, sift_f2a_ent_gone_cube,
    sift_f2a_ent_granule_cube, sift_f2a_ent_granule_rows, sift_f2a_ent_member_cubes,
    sift_f2a_ent_owns, sift_f2a_ent_part_dirty, sift_f2a_scope_excl_cube_mask,
    sift_f2a_scope_key_cube_mask, sift_f2a_scope_node_cube_needs, sift_f2a_scope_slice_cube_needs,
};
use crate::f2::cube::common::{SIFT_COV_DIRECT, SIFT_PATCH_OK};
use crate::f2::cube::cube::{
    scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner,
    sift_rs_f2a_scube_sub_tracked, sift_scube_copy, sift_scube_free, sift_smonth_find,
    sift_smonth_free,
};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_l1_excl_read, sift_rs_f2a_scube_merge_leaves, sift_scope_month_end,
    sift_scope_month_start, sift_sday_free,
};
use crate::f2::cube::object::{
    sift_rs_f2a_scope_gidx_part, sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_l1_base,
    sift_rs_f2a_scope_root_ordinal,
};
use crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_months;
use crate::f2::cube::topk::{
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_granules,
    sift_rs_f2a_scope_monthmap_nmonths,
};
use crate::f2::cube::{palloc, pfree, set_err};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostScopeEntity, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
const SIFT_PATCH_RESCAN: u32 = 1;
#[derive(Copy, Clone, Eq, PartialEq)]
enum RowMode {
    Dead,
    Live,
    All,
}
#[inline]
pub(crate) const fn need_all_mask() -> SiftScopeNeedMaskC {
    SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC {
            w: [u64::MAX, u64::MAX],
        },
        dim_mask: u32::MAX,
        map_mask: SiftMeasMaskC {
            w: [u64::MAX, u64::MAX],
        },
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
    m: *const SiftScopeMetaC,
    slice_id: u32,
    q: &SiftScopeQueryNeedsC,
    err: &mut SiftErrBuf,
) -> Result<Option<SiftScopeCubeAccC>, SiftStatus> {
    unsafe {
        crate::f2::cube::read_init_opt(|out, ok| {
            sift_f2a_scope_slice_cube_needs(m, slice_id, q.distinct, q.dim_bins, out, ok, err)
        })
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
        SiftScopeSpanC {
            all: true,
            hi_open: true,
            lo: i64::MIN,
            hi: 0,
        }
    } else {
        let end = sift_scope_month_end(month);
        SiftScopeSpanC {
            all: false,
            hi_open: end == i64::MAX,
            lo: sift_scope_month_start(month),
            hi: end,
        }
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
    ndead > SIFT_SCOPE_DELTA_GRAN_MAX
        || u64::from(ndead) * 100 > u64::from(nrows) * SIFT_SCOPE_DELTA_GRAN_PCT
}
#[inline]
fn ref_sliced(id: u32) -> bool {
    id < SIFT_SCOPE_INLINE_SCAN
}
#[inline]
fn meta_slot_cut(m: &SiftScopeMetaC) -> *const [f64; 2] {
    let mut flags = 0u32;
    let mut sc: *const [f64; 2] = ptr::null();
    unsafe {
        crate::f2::cube::abi::sift_f2a_meta_overlay_info(ptr::from_ref(m), &mut flags, &mut sc);
    }
    sc
}
unsafe fn fold_gran_cube(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dsh = (*dst).shape;
        if dsh.ndims == 0 && dsh.nrollups == 0 && dsh.ndsets == 0 {
            sift_rs_f2a_scube_merge_leaves(dst, src, err)
        } else {
            scube_merge_inner(dst, src, map, err)
        }
    }
}
struct RowsCubeArgs<'a0, 'a1, 'a2, 'a3> {
    m: *const SiftScopeMetaC,
    r: &'a0 SiftScopeL2RootC,
    gref: &'a1 SiftScopeGranRefC,
    q: &'a2 SiftScopeQueryNeedsC,
    e: *const HostScopeEntity,
    mode: RowMode,
    shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn rows_cube(
    RowsCubeArgs {
        m,
        r,
        gref,
        q,
        e,
        mode,
        shape,
        out,
        err,
    }: RowsCubeArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (mr, month) = (&*m, q.month);
        let impure = gref.slice_id != SIFT_SCOPE_PURE_GRANULE;
        let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
        let rows = {
            let p = &raw mut rows;
            (*p).want_filter = (mr.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
                != 0
                && !q.unfiltered_excl;
            (*p).has_need = q.has_need;
            (*p).need = q.need;
            &mut rows
        };
        let (mut dead, mut map) = (ptr::null(), ptr::null());
        crate::try_status!(if mode == RowMode::Dead {
            sift_f2a_ent_dead_rows(e, gref.global_granule_idx, rows, &mut map, err)
        } else {
            sift_f2a_ent_granule_rows(e, gref.global_granule_idx, rows, &mut dead, &mut map, err)
        });
        crate::try_status!(scube_init_inner(out, shape, err));
        let slot_cut = meta_slot_cut(mr);
        let rb = rows.as_rows();
        for i in 0..rb.n {
            let idx = i as usize;
            if !rb.excluded.is_null() {
                if *rb.excluded.add(idx) != 0 {
                    continue;
                }
            }
            if mode == RowMode::Live && !dead.is_null() {
                if *dead.add(idx) != 0 {
                    continue;
                }
            }
            if month != SIFT_SCOPE_NO_MONTH {
                if rb.time.is_null() {
                    continue;
                }
                if !rb.time_null.is_null() {
                    if *rb.time_null.add(idx) != 0 {
                        continue;
                    }
                }
                if scope_month_of(*rb.time.add(idx)) != month {
                    continue;
                }
            }
            if impure {
                if !rb.member_null.is_null() {
                    if *rb.member_null.add(idx) != 0 {
                        continue;
                    }
                }
                let mem = *rb.member.add(idx);
                let mut owns = false;
                let st = sift_f2a_ent_owns(e, mem, r.scope_key, &mut owns, err);
                if !st.is_ok() {
                    sift_scube_free(out);
                    return st;
                }
                if !owns {
                    continue;
                }
            }
            let st = scube_add_row_inner(out, rb, i, map, slot_cut, err);
            if !st.is_ok() {
                sift_scube_free(out);
                return st;
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scope_cube_take_out(
    acc: *mut SiftScopeCubeAccC,
    sub: *const SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let qr = &*q;
        let need = query_need_mask(qr);
        let mut loss = crate::f2::cube::abi::SiftScopeSubLossC::default();
        let mut mask = 0u32;
        crate::try_status!(sift_rs_f2a_scube_sub_tracked(
            acc, sub, need, &mut loss, &mut mask, err
        ));
        *ok_out = sub_ok(mask, qr);
        SiftStatus::Ok
    }
}
struct GranuleGrossArgs<'a0, 'a1, 'a2, 'a3> {
    m: *const SiftScopeMetaC,
    r: &'a0 SiftScopeL2RootC,
    gref: &'a1 SiftScopeGranRefC,
    q: &'a2 SiftScopeQueryNeedsC,
    e: *const HostScopeEntity,
    shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn granule_gross(
    GranuleGrossArgs {
        m,
        r,
        gref,
        q,
        e,
        shape,
        out,
        err,
    }: GranuleGrossArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let month = q.month;
        if gref.slice_id == SIFT_SCOPE_PURE_GRANULE {
            crate::try_status!(scube_init_inner(out, shape, err));
            let mut c = SiftScopeCubeAccC::default();
            let (mut map, mut ok) = (ptr::null(), false);
            let st = sift_f2a_ent_granule_cube(
                e,
                gref.global_granule_idx,
                month,
                &raw mut c,
                &mut map,
                &mut ok,
                err,
            );
            if !st.is_ok() {
                sift_scube_free(out);
                return st;
            }
            if ok {
                let st = fold_gran_cube(out, &raw const c, map, err);
                sift_scube_free(&raw mut c);
                if !st.is_ok() {
                    sift_scube_free(out);
                    return st;
                }
            }
            return SiftStatus::Ok;
        }
        if month == SIFT_SCOPE_NO_MONTH && ref_sliced(gref.slice_id) && !q.unfiltered_excl {
            let slice_opt =
                sift_pg_base::try_status!(value, read_slice_cube_opt(m, gref.slice_id, q, err));
            if let Some(mut c) = slice_opt {
                let csh = c.shape;
                if shape.ndims == 0
                    && shape.nrollups == 0
                    && shape.ndsets == 0
                    && (csh.ndims > 0 || csh.nrollups > 0 || csh.ndsets > 0)
                {
                    let st = scube_init_inner(out, shape, err);
                    if !st.is_ok() {
                        sift_scube_free(&mut c);
                        return st;
                    }
                    let st = sift_rs_f2a_scube_merge_leaves(out, &c, err);
                    sift_scube_free(&mut c);
                    return st;
                }
                *out = c;
                return SiftStatus::Ok;
            }
        }
        rows_cube(RowsCubeArgs {
            m,
            r,
            gref,
            q,
            e,
            mode: RowMode::All,
            shape,
            out,
            err,
        })
    }
}
struct ReplaceGranuleArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    acc: *mut SiftScopeCubeAccC,
    m: *const SiftScopeMetaC,
    r: &'a0 SiftScopeL2RootC,
    gref: &'a1 SiftScopeGranRefC,
    q: &'a2 SiftScopeQueryNeedsC,
    e: *const HostScopeEntity,
    st_out: &'a3 mut SiftScopeDeltaStatsC,
    err: &'a4 mut SiftErrBuf,
}
unsafe fn replace_granule(
    ReplaceGranuleArgs {
        acc,
        m,
        r,
        gref,
        q,
        e,
        st_out,
        err,
    }: ReplaceGranuleArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let shape = (*acc).shape;
        let mut gross = SiftScopeCubeAccC::default();
        let mut live = SiftScopeCubeAccC::default();
        crate::check_status(granule_gross(GranuleGrossArgs {
            m,
            r,
            gref,
            q,
            e,
            shape,
            out: &raw mut gross,
            err,
        }))?;
        let st = rows_cube(RowsCubeArgs {
            m,
            r,
            gref,
            q,
            e,
            mode: RowMode::Live,
            shape,
            out: &raw mut live,
            err,
        });
        if !st.is_ok() {
            sift_scube_free(&raw mut gross);
            return Err(st);
        }
        let mut work = SiftScopeCubeAccC::default();
        sift_scube_copy(&raw mut work, acc);
        let mut ok = false;
        let st = sift_rs_f2a_scope_cube_take_out(&raw mut work, &raw const gross, q, &mut ok, err);
        if !st.is_ok() {
            sift_scube_free(&raw mut work);
            sift_scube_free(&raw mut gross);
            sift_scube_free(&raw mut live);
            return Err(st);
        }
        if ok {
            let st = scube_merge_inner(&raw mut work, &raw const live, ptr::null(), err);
            if !st.is_ok() {
                sift_scube_free(&raw mut work);
                sift_scube_free(&raw mut gross);
                sift_scube_free(&raw mut live);
                return Err(st);
            }
            sift_scube_free(acc);
            *acc = work;
        } else {
            sift_scube_free(&raw mut work);
        }
        sift_scube_free(&raw mut gross);
        sift_scube_free(&raw mut live);
        st_out.surgical += 1;
        Ok(ok)
    }
}
pub(crate) struct ApplyDeadArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) acc: *mut SiftScopeCubeAccC,
    pub(crate) m: *const SiftScopeMetaC,
    pub(crate) r: &'a0 SiftScopeL2RootC,
    pub(crate) gref: &'a1 SiftScopeGranRefC,
    pub(crate) ndead: u32,
    pub(crate) nrows: u32,
    pub(crate) q: &'a2 SiftScopeQueryNeedsC,
    pub(crate) e: *const HostScopeEntity,
    pub(crate) st_out: &'a3 mut SiftScopeDeltaStatsC,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
unsafe fn apply_dead(
    ApplyDeadArgs {
        acc,
        m,
        r,
        gref,
        ndead,
        nrows,
        q,
        e,
        st_out,
        err,
    }: ApplyDeadArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let cov = sift_f2a_derived_classify_leaf_full(
            true,
            true,
            ndead > 0,
            true,
            !heavy_granule(ndead, nrows),
        );
        if cov == SIFT_COV_DIRECT {
            return Ok(true);
        }
        if cov == SIFT_COV_REFOLD {
            return replace_granule(ReplaceGranuleArgs {
                acc,
                m,
                r,
                gref,
                q,
                e,
                st_out,
                err,
            });
        }
        let shape = (*acc).shape;
        let mut dead = SiftScopeCubeAccC::default();
        crate::check_status(rows_cube(RowsCubeArgs {
            m,
            r,
            gref,
            q,
            e,
            mode: RowMode::Dead,
            shape,
            out: &raw mut dead,
            err,
        }))?;
        let dead_rc = dead.row_count;
        let mut ok = true;
        if dead_rc > 0 {
            let st = sift_rs_f2a_scope_cube_take_out(acc, &raw const dead, q, &mut ok, err);
            if !st.is_ok() {
                sift_scube_free(&raw mut dead);
                return Err(st);
            }
        }
        sift_scube_free(&raw mut dead);
        st_out.subtracted += 1;
        Ok(ok)
    }
}
pub(crate) struct GranuleContributionArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) m: *const SiftScopeMetaC,
    pub(crate) r: &'a0 SiftScopeL2RootC,
    pub(crate) gref: &'a1 SiftScopeGranRefC,
    pub(crate) ndead: u32,
    pub(crate) q: &'a2 SiftScopeQueryNeedsC,
    pub(crate) e: *const HostScopeEntity,
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) acc: *mut SiftScopeCubeAccC,
    pub(crate) st_out: &'a3 mut SiftScopeDeltaStatsC,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
unsafe fn granule_contribution(
    GranuleContributionArgs {
        m,
        r,
        gref,
        ndead,
        q,
        e,
        shape,
        acc,
        st_out,
        err,
    }: GranuleContributionArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let month = q.month;
        let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
        if ndead == 0 && pure {
            let mut c = SiftScopeCubeAccC::default();
            let (mut map, mut ok, mut has_cb) = (ptr::null(), false, false);
            crate::try_status!(crate::f2::cube::abi::sift_f2a_ent_granule_cube_opt(
                crate::f2::cube::abi::SiftF2aEntGranuleCubeOptArgs {
                    e,
                    gidx: gref.global_granule_idx,
                    month,
                    out: &raw mut c,
                    map_out: &mut map,
                    has_cb_out: &mut has_cb,
                    ok_out: &mut ok,
                    err
                }
            ));
            if has_cb {
                if ok {
                    let st = fold_gran_cube(acc, &raw const c, map, err);
                    sift_scube_free(&raw mut c);
                    return st;
                }
                return SiftStatus::Ok;
            }
        }
        if ndead == 0 && ref_sliced(gref.slice_id) && !q.unfiltered_excl {
            let slice_opt =
                sift_pg_base::try_status!(value, read_slice_cube_opt(m, gref.slice_id, q, err));
            if let Some(mut c) = slice_opt {
                if month == SIFT_SCOPE_NO_MONTH {
                    let st = fold_gran_cube(acc, &c, ptr::null(), err);
                    sift_scube_free(&mut c);
                    return st;
                }
                if !c.has_time {
                    sift_scube_free(&mut c);
                    return SiftStatus::Ok;
                }
                let lo_m = scope_month_of(c.time_min);
                let hi_m = scope_month_of(c.time_max);
                if hi_m < month || lo_m > month {
                    sift_scube_free(&mut c);
                    return SiftStatus::Ok;
                }
                if lo_m == month
                    && hi_m == month
                    && (r.flags & SIFT_L2_NULL_TIME_KNOWN) != 0
                    && (r.flags & SIFT_L2_HAS_NULL_TIME) == 0
                {
                    let st = fold_gran_cube(acc, &c, ptr::null(), err);
                    sift_scube_free(&mut c);
                    return st;
                }
                sift_scube_free(&mut c);
            }
        }
        let mut c = SiftScopeCubeAccC::default();
        crate::try_status!(rows_cube(RowsCubeArgs {
            m,
            r,
            gref,
            q,
            e,
            mode: RowMode::Live,
            shape,
            out: &raw mut c,
            err
        }));
        st_out.granule_scans += 1;
        let st = scube_merge_inner(acc, &raw const c, ptr::null(), err);
        sift_scube_free(&raw mut c);
        st
    }
}
pub(crate) mod live;
pub(crate) mod patch;
pub use live::*;
pub use patch::*;
