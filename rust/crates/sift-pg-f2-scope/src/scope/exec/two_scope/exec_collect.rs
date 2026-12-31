use super::exec_emit::TwoSpoolBuf;
use super::{
    CollectDesc, FlatGroup, FlatMembers, TwoEmitGroupC, collect_groups, flat_group, groups_of_member, leaves_of,
    slots_are_exact,
};
pub(super) use crate::abi::consts::{SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM};
pub(super) use crate::f2::consts::SIFT_PREAGG_VQUAL_MAX_SPANS;
pub use crate::f2::consts::STWO_KEY_RDIM_PAY;
pub use crate::f2::consts::{STWO_KEY_CONST, STWO_KEY_SPINE};
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::SiftScopeDimSetC;
use crate::f2::scope::common::check_interrupts_rs;
pub(super) use crate::f2::scope::common::{DATEVAL_NOBEGIN, DATEVAL_NOEND};
pub(super) use crate::f2::scope::common::{SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_KEYS};
use crate::f2::scope::exec::dimensions::sift_f2_scope_select_dim;
use crate::f2::scope::exec::run::abi::{CSiftF2ScopeCfg, DIST_FALLBACK_MAX_MEMBERS, SIFT_SMETA_ENTITY_MONTH};
use crate::f2::scope::exec::run::cube::OwnedCube;
use crate::f2::scope::exec::run::dim_fetch::read_cube;
use crate::f2::scope::exec::run::pg::{
    PV_TWO_DIM, PV_TWO_FLAT, PV_TWO_PERIOD, PV_TWO_SPAN, PV_TWO_STAGE, f2s_pg_phase_visit, pg_mcxt_reset,
    scope_entity_month_cube, scube_dset_ids,
};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::f2::scope::store::state::CSiftScopeListMeasure;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{
    CSiftAggSpec, CSiftF2Store, CSiftStarDim, SiftColPred, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeLeafAggC,
};
use core::mem::{offset_of, size_of};
use sift_abi::HostRel;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::pg::USECS_PER_DAY;
use sift_f2_agg::two_scope::{
    DaySpan, DimSetSpec, SIFT_SCOPE_LIST_ENUM_MAX, ScopeMonthWindowC, TwoScopeDimFilter, intersect_day_spans,
    month_bounds_for_ent_month, window_from_days,
};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_SKIP, scope_month_first};
use sift_host::SiftError;
pub(super) use sift_pg_agg_plan::plan::abi::unnest::{
    SIFT_TWO_CELLS_MAX_AGGS, SIFT_TWO_EXT_MAGIC, STWO_AGG_BIN_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_STAR,
    STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL, STWO_AGG_GROUPING,
};
pub use sift_pg_agg_plan::plan::abi::unnest::{STWO_KEY_ATTR, STWO_KEY_MONTH};

pub(super) const TWO_SCOPE_MAX_DIM_FILTERS: usize = 16;
pub(super) use crate::abi::consts::{SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI};
pub(super) use crate::f2::consts::SIFT_AGG_JOINED_DIM;
pub(super) use crate::f2::consts::{SIFT_DATEBIN_MONTH, SIFT_MUNIT_MONTH};
pub(super) use crate::f2::consts::{SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_SCOPE_READY};
pub(super) use crate::f2::scope::common::{SIFT_SDIM_DICT, SIFT_SDIM_INT};
pub(super) const STWO_AGG_FACT_AVG: u32 = 4;
pub use crate::shared::{CSiftTwoExtPlan, CSiftTwoKeyPlan};
pub use sift_pg_agg_plan::plan::abi::unnest::{CSiftTwoAggMap, CSiftTwoCellsPlan};

#[derive(Copy, Clone, Default, Debug)]
pub struct KeySlotBind {
    pub dim: i32,
    pub is_str: bool,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct AggSlotPlan {
    pub bin_mask: u8,
    pub enum_idx: i8,
    pub need_bins: bool,
    pub is_dist_ent: bool,
}

#[derive(Copy, Clone, Debug)]
pub(super) struct DimFilter {
    pub(super) dim: i32,
    pub(super) pred_idx: usize,
    pub(super) is_str: bool,
    pub(super) str_code: i64,
    pub(super) str_missing: bool,
    pub(super) set: SiftScopeDimSetC,
}

#[derive(Debug)]
pub struct TwoScopePlan {
    pub outer_spec: *const CSiftAggSpec,
    pub ext: *const CSiftTwoExtPlan,
    pub inner_spec: *const CSiftAggSpec,
    pub store: *const CSiftF2Store,
    pub index: *mut HostRel,
    pub ord: i32,
    pub excl_col: i32,
    pub rdim_idx: i32,
    pub rdim: *const CSiftStarDim,
    pub scope_dim: *const CSiftStarDim,
    pub lm: *const CSiftScopeListMeasure,
    pub list_copy: CSiftScopeListMeasures,
    pub cfg: CSiftF2ScopeCfg,
    pub measures: SiftMeasMaskC,
    pub list_need_mask: u32,
    pub dim_mask: u32,
    pub used_enum_mask: u32,
    pub need_bins: bool,
    pub need_minmax: bool,
    pub need_dist_ent: bool,
    pub has_month_key: bool,
    pub months: Vec<i32>,
    pub scratch: *mut sift_abi::HostMemCtx,
    pub stage: TwoSpoolBuf,
    pub val_ecol: i32,
    pub preds: *const SiftColPred,
    pub npred: usize,
    pub(super) dflt: Vec<DimFilter>,
    pub(super) base_spans: Vec<DaySpan>,
    pub kbind: [KeySlotBind; SIFT_AGG_MAX_KEYS],
    pub skbind: [KeySlotBind; SIFT_STAR_MAX_KEYS],
    pub aplan: [AggSlotPlan; SIFT_TWO_CELLS_MAX_AGGS],
}

#[inline]
pub(super) fn mm_set(m: &mut SiftMeasMaskC, slot: u32) {
    let w = (slot / 64) as usize;
    if w < m.w.len() {
        m.w[w] |= 1u64 << (slot & 63);
    }
}

pub(super) fn find_scope_dim(cfg: &CSiftF2ScopeCfg, leaf: i32) -> i32 {
    for d in 0..usize::from(cfg.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        let k = cfg.dim_desc[d].kind;
        if cfg.dim_leaf[d] == leaf && (k == SIFT_SDIM_INT || k == SIFT_SDIM_DICT) {
            return d as i32;
        }
    }
    -1
}

fn make_collect_desc(tp: &TwoScopePlan, period_row: u32, month_bucket: i32) -> CollectDesc {
    let (lm, outer, ext) = unsafe { (&*tp.lm, &*tp.outer_spec, &*tp.ext) };
    let mut d = CollectDesc {
        avg_slot: i32::from(lm.avg_slot),
        cnt_slot: i32::from(lm.cnt_slot),
        nenums: i32::from(lm.nenums),
        enum_slots: [0; SIFT_SCOPE_LIST_ENUM_MAX],
        list_need_mask: tp.list_need_mask,
        used_enum_mask: tp.used_enum_mask,
        out_dim_mask: 0,
        str_out_dim_mask: 0,
        need_bins: tp.need_bins,
        need_minmax: tp.need_minmax,
        period_row,
        month_bucket,
    };
    for e in 0..usize::from(lm.nenums).min(SIFT_SCOPE_LIST_ENUM_MAX) {
        d.enum_slots[e] = i32::from(lm.enums[e].slot);
    }
    let mut add_binds = |binds: &[KeySlotBind]| {
        for b in binds {
            if b.dim >= 0 {
                let bit = 1u32 << (b.dim as u32);
                d.out_dim_mask |= bit;
                if b.is_str {
                    d.str_out_dim_mask |= bit;
                }
            }
        }
    };
    add_binds(&tp.kbind[..outer.keys.len()]);
    add_binds(&tp.skbind[..(ext.n_spine_keys.max(0) as usize)]);
    d
}

unsafe fn stage_members(tp: &mut TwoScopePlan, g: &mut TwoEmitGroupC, mut ids: &[i64]) -> Result<(), SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_STAGE);
        let hdr_sz = offset_of!(TwoEmitGroupC, cnt);
        while !ids.is_empty() {
            let take = ids.len().min(SIFT_VEC_LEN);
            g.neids = take as u32;
            let hb = sift_pg_base::guard::opt_slice(core::ptr::from_ref(g).cast::<u8>(), hdr_sz);
            tp.stage.write_bytes(hb)?;
            let ib = crate::guard::opt_slice(ids.as_ptr().cast::<u8>(), take * size_of::<i64>());
            tp.stage.write_bytes(ib)?;
            ids = &ids[take..];
        }
        Ok(())
    }
}

unsafe fn ent_month_fallback_ok(sc: &ScopeHandle, c: &SiftScopeCubeAccC, spans: &[DaySpan]) -> Option<(i32, i32)> {
    unsafe {
        let meta = sc.meta();
        if !sc.changed().is_empty()
            || (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0
            || meta.entity_month.len == 0
            || sc.any_dirty()
            || sc.has_added()
            || c.shape.ndsets == 0
            || c.dset[0].is_null()
            || (*c.dset[0]).overflow
            || (*c.dset[0]).n > DIST_FALLBACK_MAX_MEMBERS
        {
            return None;
        }
        month_bounds_for_ent_month(spans)
    }
}

/// The cube that one member has in the months, when it has rows there.
unsafe fn read_member_cube(
    sc: &ScopeHandle,
    member: i64,
    (mo_lo, mo_hi): (i32, i32),
    with_excluded: bool,
    shape: crate::shared::SiftScopeShapeC,
) -> Result<Option<OwnedCube>, SiftError> {
    check_interrupts_rs()?;
    let mut cube = OwnedCube::default();
    // SAFETY: the scope is open, and the reader fills an empty cube.
    let got = unsafe {
        scope_entity_month_cube(sc.meta(), member, mo_lo, mo_hi, true, with_excluded, shape, cube.raw_mut())?
    };
    Ok(got.then_some(cube))
}

unsafe fn members_of(cube: &SiftScopeCubeAccC, set: usize) -> &[i64] {
    let mut n = 0u32;
    // SAFETY: the caller passes an initialized cube; its set holds `n` values.
    unsafe { crate::guard::opt_slice(scube_dset_ids(cube, set as u32, &mut n), n as usize) }
}

unsafe fn dim_filters(tp: &TwoScopePlan) -> Vec<TwoScopeDimFilter<'static>> {
    let filter = |df: &DimFilter| {
        // SAFETY: the plan holds the predicate of each filter, and the values of its set live as long as the plan.
        let (pr, ival, vals) = unsafe {
            let pr = &*tp.preds.add(df.pred_idx);
            let ival = if pr.nvals > 0 { (*pr.vals).v.i } else { 0 };
            (pr, ival, crate::guard::opt_slice(df.set.vals, df.set.n as usize))
        };
        TwoScopeDimFilter {
            dim: df.dim.max(0) as usize,
            op: pr.op,
            is_str: df.is_str,
            ival,
            str_code: df.str_code,
            str_missing: df.str_missing,
            set: DimSetSpec { vals, has_null: df.set.has_null, missing: df.set.missing, empty: df.set.empty },
        }
    };
    tp.dflt.iter().map(filter).collect()
}

unsafe fn collect_dim_groups(
    tp: &mut TwoScopePlan,
    sc: &ScopeHandle,
    c: &OwnedCube,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
) -> Result<bool, SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_DIM);
        let Some((sd, nk, _, dim_slot)) = sift_f2_scope_select_dim(&raw const **c, -1, tp.dim_mask) else {
            return Ok(false);
        };
        let avg_slot = (*tp.lm).avg_slot;
        let has_bins = |l: &SiftScopeLeafAggC| l.zflags & SIFT_SLA_BINS != 0;
        if tp.need_bins && !leaves_of(c).get(usize::from(avg_slot)).is_some_and(has_bins) {
            return Ok(false);
        }
        let raw_half = crate::host::sift_mem_raw_bytes(0) / 2;
        let cap_lim = raw_half.min(0x3fff_ffff) / (size_of::<TwoEmitGroupC>() + 5 * size_of::<u32>());
        if (*sd).ngroups as usize > cap_lim {
            return Ok(false);
        }
        let desc = make_collect_desc(tp, period_row, month_bucket);
        let filters = dim_filters(tp);
        let Some((mut groups, mut collector)) = collect_groups(c, &*sd, nk, &dim_slot, &desc, &filters) else {
            return Ok(false);
        };
        let bytes = crate::guard::opt_slice(groups.as_ptr().cast::<u8>(), size_of_val(&groups[..]));
        tp.stage.write_bytes(bytes)?;
        if !tp.need_dist_ent || groups.is_empty() {
            return Ok(true);
        }
        let Some(months) = ent_month_fallback_ok(sc, c, spans) else {
            return Ok(false);
        };
        for (n, &member) in (1..).zip(members_of(c, 0)) {
            let Some(cube) = read_member_cube(sc, member, months, tp.excl_col == 0, c.shape)? else {
                continue;
            };
            let Some((dim, nk, _, slots)) = sift_f2_scope_select_dim(&raw const *cube, -1, tp.dim_mask) else {
                return Ok(false);
            };
            if leaves_of(&cube).get(usize::from(avg_slot)).is_none_or(|l| l.zflags & SIFT_SLA_SKIP != 0) {
                return Ok(false);
            }
            let Some(found) = groups_of_member(&mut collector, &cube, &*dim, nk, &slots, avg_slot, &filters, n) else {
                return Ok(false);
            };
            for g in found {
                stage_members(tp, &mut groups[g], &[member])?;
            }
        }
        Ok(true)
    }
}

unsafe fn collect_flat_group(
    tp: &mut TwoScopePlan,
    sc: &ScopeHandle,
    c: &OwnedCube,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
) -> Result<bool, SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_FLAT);
        let desc = make_collect_desc(tp, period_row, month_bucket);
        let filter_meas = sc.dset_filter_meas();
        let (mut g, members) = match flat_group(c, &desc, tp.need_dist_ent, filter_meas) {
            FlatGroup::Unanswered => return Ok(false),
            FlatGroup::Empty => return Ok(true),
            FlatGroup::Rows(g, members) => (g, members),
        };
        tp.stage.write_bytes(crate::guard::opt_slice((&raw const g).cast::<u8>(), size_of::<TwoEmitGroupC>()))?;
        match members {
            FlatMembers::NotNeeded => {}
            FlatMembers::Set(set) => stage_members(tp, &mut g, members_of(c, set))?,
            FlatMembers::Probe => {
                let Some(months) = ent_month_fallback_ok(sc, c, spans) else {
                    return Ok(false);
                };
                for &member in members_of(c, 0) {
                    let Some(cube) = read_member_cube(sc, member, months, tp.excl_col == 0, c.shape)? else {
                        continue;
                    };
                    let leaf = leaves_of(&cube).get(usize::from((*tp.lm).avg_slot));
                    let Some(leaf) = leaf.filter(|l| l.zflags & SIFT_SLA_SKIP == 0) else {
                        return Ok(false);
                    };
                    if cube.row_count > leaf.nnull {
                        stage_members(tp, &mut g, &[member])?;
                    }
                }
            }
        }
        Ok(true)
    }
}

unsafe fn collect_span_cube(
    tp: &mut TwoScopePlan,
    sc: &ScopeHandle,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
) -> Result<bool, SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_SPAN);
        let desc = make_collect_desc(tp, period_row, month_bucket);
        pg_mcxt_reset(tp.scratch);
        let mut acc: Option<OwnedCube> = None;
        for &sp in spans {
            let w = if tp.cfg.time_leaf >= 0 {
                window_from_days(sp, tp.cfg.time_unit)
            } else {
                ScopeMonthWindowC::default()
            };
            if w.empty {
                continue;
            }
            if w.ranged && w.has_lo && !w.hi_max && i64::from(w.last) - i64::from(w.first) >= 600 {
                return Ok(false);
            }
            let mut inexact = false;
            let cube = read_cube(sc, root, key, *q, &w, &mut inexact)?;
            if inexact || cube.as_ref().is_some_and(|c| !slots_are_exact(leaves_of(c), &desc)) {
                return Ok(false);
            }
            match (&mut acc, cube) {
                (_, None) => {}
                (Some(acc), Some(cube)) => acc.merge(&cube)?,
                (None, cube) => acc = cube,
            }
        }
        match acc {
            None => Ok(true),
            Some(acc) if tp.dim_mask != 0 => collect_dim_groups(tp, sc, &acc, spans, period_row, month_bucket),
            Some(acc) => collect_flat_group(tp, sc, &acc, spans, period_row, month_bucket),
        }
    }
}

pub(super) unsafe fn collect_period(
    tp: &mut TwoScopePlan,
    sc: &ScopeHandle,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    spans: &[DaySpan],
    period_row: u32,
) -> Result<bool, SiftError> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_PERIOD);
        if !tp.has_month_key {
            return collect_span_cube(tp, sc, root, key, q, spans, period_row, 0);
        }
        let mut i = 0usize;
        for &sp in spans {
            let w = window_from_days(sp, tp.cfg.time_unit);
            if w.has_lo {
                i += tp.months[i..].partition_point(|&m| m < w.first);
            }
            let take = if !w.ranged || w.hi_max {
                tp.months.len() - i
            } else {
                tp.months[i..].iter().take_while(|&&m| m <= w.last).count()
            };
            let end = i + take;
            for idx in i..end {
                let m = tp.months[idx];
                let ms = DaySpan {
                    lo: scope_month_first(m) / USECS_PER_DAY,
                    hi: (scope_month_first(m + 1) / USECS_PER_DAY) - 1,
                };
                if ms.lo < SIFT_PAG_MONTH_DAY_MIN || ms.hi > SIFT_PAG_MONTH_DAY_MAX {
                    return Ok(false);
                }
                let mut ok_d = false;
                let _ = crate::host::sift_agg_preagg_month_start_date(m, &mut ok_d);
                if !ok_d {
                    return Ok(false);
                }
                let Some(isect) = intersect_day_spans(spans, &[ms], SIFT_PREAGG_VQUAL_MAX_SPANS) else {
                    return Ok(false);
                };
                if !collect_span_cube(tp, sc, root, key, q, &isect, period_row, m)? {
                    return Ok(false);
                }
            }
            i = end;
        }
        Ok(true)
    }
}
