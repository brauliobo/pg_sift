use super::exec_emit::TwoSpoolBuf;
use super::{
    SiftRsTwoScopeCollectDimGroupsArgs, SiftRsTwoScopeEntMonthMatchArgs, TwoEmitGroupC,
    TwoScopeCollectDescC, TwoScopeDimFilterC, sift_rs_two_scope_build_flat_group,
    sift_rs_two_scope_collect_dim_groups, sift_rs_two_scope_collector_drop,
    sift_rs_two_scope_cube_slots_exact, sift_rs_two_scope_ent_month_match,
};
pub(super) use crate::abi::consts::{SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM};
pub(super) use crate::f2::consts::SIFT_PREAGG_VQUAL_MAX_SPANS;
pub use crate::f2::consts::STWO_KEY_RDIM_PAY;
pub use crate::f2::consts::{STWO_KEY_CONST, STWO_KEY_SPINE};
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::check_interrupts;
pub(super) use crate::f2::scope::common::{DATEVAL_NOBEGIN, DATEVAL_NOEND};
pub(super) use crate::f2::scope::common::{SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_KEYS};
use crate::f2::scope::exec::core::SiftScopeDimSetC;
use crate::f2::scope::exec::dimensions::sift_f2_scope_select_dim;
use crate::f2::scope::exec::run::abi::{
    CSiftF2ScopeCfg, DIST_FALLBACK_MAX_MEMBERS, SIFT_SMETA_ENTITY_MONTH,
};
use crate::f2::scope::exec::run::dim_fetch::{ReadCubeArgs, read_cube};
use crate::f2::scope::exec::run::pg::{
    PV_TWO_DIM, PV_TWO_FLAT, PV_TWO_PERIOD, PV_TWO_SPAN, PV_TWO_STAGE, ScopeEntityMonthCubeArgs,
    f2s_pg_phase_visit, pg_mcxt_reset, scope_entity_month_cube, scope_view, scube_dset_ids,
    scube_free, scube_merge,
};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::f2::scope::store::state::CSiftScopeListMeasure;
use crate::shared::{
    CSiftAggSpec, CSiftF2Store, CSiftStarDim, SiftColPred, SiftMeasMaskC, SiftScopeCubeAccC,
};
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::pg::USECS_PER_DAY;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    DaySpan, SIFT_SCOPE_LIST_ENUM_MAX, ScopeMonthWindowC, intersect_day_spans,
    month_bounds_for_ent_month, window_from_days,
};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, scope_month_first};
pub(super) use sift_pg_agg_plan::plan::abi::unnest::{
    SIFT_TWO_CELLS_MAX_AGGS, SIFT_TWO_EXT_MAGIC, STWO_AGG_BIN_COUNT, STWO_AGG_DIST_ATTR,
    STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL, STWO_AGG_GROUPING,
};
pub use sift_pg_agg_plan::plan::abi::unnest::{STWO_KEY_ATTR, STWO_KEY_MONTH};
use sift_pg_base::zero::FromZeros;
pub(super) const TWO_SCOPE_MAX_DIM_FILTERS: usize = 16;
pub(super) use crate::abi::consts::{SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI};
pub(super) use crate::f2::consts::SIFT_AGG_JOINED_DIM;
pub(super) use crate::f2::consts::{SIFT_DATEBIN_MONTH, SIFT_MUNIT_MONTH};
pub(super) use crate::f2::consts::{
    SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_SCOPE_READY,
};
pub(super) use crate::f2::scope::common::SIFT_SERVE_DELTA_CUBE;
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
pub(super) use crate::f2::scope::exec::run::exec::mm_test;
pub(super) fn find_scope_dim(cfg: &CSiftF2ScopeCfg, leaf: i32) -> i32 {
    for d in 0..usize::from(cfg.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        let k = cfg.dim_desc[d].kind;
        if cfg.dim_leaf[d] == leaf && (k == SIFT_SDIM_INT || k == SIFT_SDIM_DICT) {
            return d as i32;
        }
    }
    -1
}
fn make_collect_desc(
    tp: &TwoScopePlan,
    period_row: u32,
    month_bucket: i32,
) -> TwoScopeCollectDescC {
    let (lm, outer, ext) = unsafe { (&*tp.lm, &*tp.outer_spec, &*tp.ext) };
    let mut d = TwoScopeCollectDescC {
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
    add_binds(&tp.kbind[..(outer.nkeys.max(0) as usize)]);
    add_binds(&tp.skbind[..(ext.n_spine_keys.max(0) as usize)]);
    d
}
unsafe fn stage_members(
    tp: &mut TwoScopePlan,
    g: &mut TwoEmitGroupC,
    mut ids: &[i64],
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_STAGE);
        let hdr_sz = offset_of!(TwoEmitGroupC, cnt);
        while !ids.is_empty() {
            let take = ids.len().min(SIFT_VEC_LEN);
            g.neids = take as u32;
            let hb = slice::from_raw_parts(core::ptr::from_ref(g).cast::<u8>(), hdr_sz);
            tp.stage.write_bytes(hb, err)?;
            let ib = slice::from_raw_parts(ids.as_ptr().cast::<u8>(), take * size_of::<i64>());
            tp.stage.write_bytes(ib, err)?;
            ids = &ids[take..];
        }
        Ok(())
    }
}
unsafe fn ent_month_fallback_ok(
    sc: *const sift_abi::HostScope,
    c: &SiftScopeCubeAccC,
    spans: &[DaySpan],
) -> Option<(i32, i32)> {
    unsafe {
        let sv = scope_view(sc);
        let meta = &*sv.meta;
        if sv.nchanged != 0
            || (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0
            || meta.entity_month.len == 0
            || sv.any_dirty()
            || !sv.added.is_null()
            || c.shape.ndsets == 0
            || c.dset[0].is_null()
            || { (*c.dset[0]).overflow || (*c.dset[0]).n > DIST_FALLBACK_MAX_MEMBERS }
        {
            return None;
        }
        month_bounds_for_ent_month(spans)
    }
}
unsafe fn collect_dim_groups(
    tp: &mut TwoScopePlan,
    sc: *mut sift_abi::HostScope,
    c: &SiftScopeCubeAccC,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_DIM);
        let (mut sd, mut nk) = (ptr::null(), 0u32);
        let mut rdims = [0u8; 4];
        let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
        if !sift_f2_scope_select_dim(
            c,
            -1,
            tp.dim_mask,
            &mut sd,
            &mut nk,
            rdims.as_mut_ptr(),
            dim_slot.as_mut_ptr(),
        ) {
            return Ok(false);
        }
        let avg_slot = (*tp.lm).avg_slot;
        if tp.need_bins
            && (!c.shape.dim_bins
                || !mm_test(c.shape.bin_meas, u32::from(avg_slot))
                || ((*c.leaf.add(usize::from(avg_slot))).zflags & SIFT_SLA_BINS) == 0)
        {
            return Ok(false);
        }
        let ng_in = (*sd).ngroups;
        let raw_half = crate::host::sift_mem_raw_bytes(0) / 2;
        let cap_lim =
            raw_half.min(0x3fff_ffff) / (size_of::<TwoEmitGroupC>() + 5 * size_of::<u32>());
        if (ng_in as usize) > cap_lim {
            return Ok(false);
        }
        let desc = make_collect_desc(tp, period_row, month_bucket);
        let mut flts: Vec<TwoScopeDimFilterC> = Vec::with_capacity(tp.dflt.len());
        for df in &tp.dflt {
            let pr = &*tp.preds.add(df.pred_idx);
            flts.push(TwoScopeDimFilterC {
                dim: df.dim,
                op: pr.op,
                is_str: df.is_str,
                ival: if pr.nvals > 0 { (*pr.vals).v.i } else { 0 },
                str_code: df.str_code,
                str_missing: df.str_missing,
                set_vals: df.set.vals,
                set_n: df.set.n,
                set_has_null: df.set.has_null,
                set_missing: df.set.missing,
                set_empty: df.set.empty,
            });
        }
        let mut groups: Vec<TwoEmitGroupC> = vec![FromZeros::new_zeroed(); (ng_in as usize).max(1)];
        let (mut ngroups, mut handle) = (0u32, ptr::null_mut());
        let ok_col = sift_rs_two_scope_collect_dim_groups(SiftRsTwoScopeCollectDimGroupsArgs {
            cube: c,
            sd,
            nk,
            dim_slot: dim_slot.as_ptr(),
            d: &desc,
            filters: flts.as_ptr(),
            nfilters: flts.len() as i32,
            out_groups: groups.as_mut_ptr(),
            ngroups_out: &mut ngroups,
            handle_out: if tp.need_dist_ent {
                &mut handle
            } else {
                ptr::null_mut()
            },
        });
        if !ok_col {
            sift_rs_two_scope_collector_drop(handle.cast());
            return Ok(false);
        }
        let ng = ngroups as usize;
        if ng > 0 {
            let gb = slice::from_raw_parts(
                groups.as_ptr().cast::<u8>(),
                ng * size_of::<TwoEmitGroupC>(),
            );
            if let Err(s) = tp.stage.write_bytes(gb, err) {
                sift_rs_two_scope_collector_drop(handle.cast());
                return Err(s);
            }
        }
        if !tp.need_dist_ent || ng == 0 {
            sift_rs_two_scope_collector_drop(handle.cast());
            return Ok(true);
        }
        let Some((mo_lo, mo_hi)) = ent_month_fallback_ok(sc, c, spans) else {
            sift_rs_two_scope_collector_drop(handle.cast());
            return Ok(false);
        };
        let sv = scope_view(sc);
        let mut nent = 0u32;
        let ids_p = scube_dset_ids(c, 0, &mut nent);
        let ids = crate::guard::opt_slice(ids_p, nent as usize);
        let mut ret = Ok(true);
        for (ei, &eid) in ids.iter().enumerate() {
            if let Err(s) = check_interrupts(err) {
                ret = Err(s);
                break;
            }
            let mut ec = SiftScopeCubeAccC::default();
            let got = match scope_entity_month_cube(ScopeEntityMonthCubeArgs {
                meta: sv.meta,
                eid,
                mo_lo,
                mo_hi,
                include_live: true,
                include_excl: tp.excl_col == 0,
                shape: c.shape,
                out: &mut ec,
                err,
            }) {
                Ok(g) => g,
                Err(s) => {
                    ret = Err(s);
                    break;
                }
            };
            if !got {
                continue;
            }
            let (mut esd, mut enk) = (ptr::null(), 0u32);
            let mut erdims = [0u8; 4];
            let mut edim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
            if !sift_f2_scope_select_dim(
                &ec,
                -1,
                tp.dim_mask,
                &mut esd,
                &mut enk,
                erdims.as_mut_ptr(),
                edim_slot.as_mut_ptr(),
            ) || ((*ec.leaf.add(usize::from(avg_slot))).zflags
                & sift_f2_cube::shape::SIFT_SLA_SKIP)
                != 0
            {
                scube_free(&mut ec);
                ret = Ok(false);
                break;
            }
            let eng = (*esd).ngroups;
            let mut matched = vec![0u32; (eng as usize).max(1)];
            let mut nmatched = 0u32;
            let mok = sift_rs_two_scope_ent_month_match(SiftRsTwoScopeEntMonthMatchArgs {
                handle: handle.cast(),
                c: &ec,
                esd,
                enk,
                edim_slot: edim_slot.as_ptr(),
                avg_slot: i32::from(avg_slot),
                filters: flts.as_ptr(),
                nfilters: flts.len() as i32,
                ei_plus_1: (ei + 1) as u32,
                out_matched_idx: matched.as_mut_ptr(),
                nmatched_out: &mut nmatched,
            });
            scube_free(&mut ec);
            if !mok {
                ret = Ok(false);
                break;
            }
            for &mi in &matched[..(nmatched as usize)] {
                if let Err(s) = stage_members(tp, &mut groups[mi as usize], &[eid], err) {
                    ret = Err(s);
                    break;
                }
            }
            if ret.is_err() {
                break;
            }
        }
        sift_rs_two_scope_collector_drop(handle.cast());
        ret
    }
}
unsafe fn collect_flat_group(
    tp: &mut TwoScopePlan,
    sc: *mut sift_abi::HostScope,
    c: &SiftScopeCubeAccC,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_FLAT);
        let desc = make_collect_desc(tp, period_row, month_bucket);
        let sv = scope_view(sc);
        let mut g: TwoEmitGroupC = FromZeros::new_zeroed();
        let rc = sift_rs_two_scope_build_flat_group(
            c,
            &desc,
            tp.need_dist_ent,
            sv.dset_filter_meas,
            &mut g,
        );
        if rc < 0 {
            return Ok(false);
        }
        if rc == 0 {
            return Ok(true);
        }
        let gb = slice::from_raw_parts((&raw const g).cast::<u8>(), size_of::<TwoEmitGroupC>());
        tp.stage.write_bytes(gb, err)?;
        if rc == 2 || rc == 3 {
            let mut n = 0u32;
            let ids_p = scube_dset_ids(c, if rc == 2 { 0 } else { 1 }, &mut n);
            let ids = crate::guard::opt_slice(ids_p, n as usize);
            stage_members(tp, &mut g, ids, err)?;
        } else if rc == 4 {
            let Some((mo_lo, mo_hi)) = ent_month_fallback_ok(sc, c, spans) else {
                return Ok(false);
            };
            let avg_slot = usize::from((*tp.lm).avg_slot);
            let mut n = 0u32;
            let ids_p = scube_dset_ids(c, 0, &mut n);
            let ids = crate::guard::opt_slice(ids_p, n as usize);
            for &eid in ids {
                check_interrupts(err)?;
                let mut ec = SiftScopeCubeAccC::default();
                if !(scope_entity_month_cube(ScopeEntityMonthCubeArgs {
                    meta: sv.meta,
                    eid,
                    mo_lo,
                    mo_hi,
                    include_live: true,
                    include_excl: tp.excl_col == 0,
                    shape: c.shape,
                    out: &mut ec,
                    err,
                })?) {
                    continue;
                }
                let lf = &*ec.leaf.add(avg_slot);
                if (lf.zflags & sift_f2_cube::shape::SIFT_SLA_SKIP) != 0 {
                    scube_free(&mut ec);
                    return Ok(false);
                }
                let has_nn = ec.row_count > lf.nnull;
                scube_free(&mut ec);
                if has_nn {
                    stage_members(tp, &mut g, &[eid], err)?;
                }
            }
        }
        Ok(true)
    }
}
struct CollectSpanCubeArgs<'a0, 'a1, 'a2, 'a3> {
    tp: &'a0 mut TwoScopePlan,
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &'a1 CSiftScopeQueryNeeds,
    spans: &'a2 [DaySpan],
    period_row: u32,
    month_bucket: i32,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn collect_span_cube(
    CollectSpanCubeArgs {
        tp,
        sc,
        root,
        key,
        q,
        spans,
        period_row,
        month_bucket,
        err,
    }: CollectSpanCubeArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_SPAN);
        let desc = make_collect_desc(tp, period_row, month_bucket);
        pg_mcxt_reset(tp.scratch);
        let (mut acc, mut have) = (SiftScopeCubeAccC::default(), false);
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
                if have {
                    scube_free(&mut acc);
                }
                return Ok(false);
            }
            let (mut c, mut inexact) = (SiftScopeCubeAccC::default(), false);
            let has = match read_cube(ReadCubeArgs {
                sc,
                root,
                key,
                q: *q,
                w: &w,
                out: &mut c,
                inexact: &mut inexact,
                err,
            }) {
                Ok(h) => h,
                Err(s) => {
                    if have {
                        scube_free(&mut acc);
                    }
                    return Err(s);
                }
            };
            if inexact || (has && !(sift_rs_two_scope_cube_slots_exact(&c, &desc))) {
                if has {
                    scube_free(&mut c);
                }
                if have {
                    scube_free(&mut acc);
                }
                return Ok(false);
            }
            if !has {
                continue;
            }
            if !have {
                acc = c;
                have = true;
            } else {
                let mres = scube_merge(&mut acc, &c, err);
                scube_free(&mut c);
                if let Err(s) = mres {
                    scube_free(&mut acc);
                    return Err(s);
                }
            }
        }
        if !have {
            return Ok(true);
        }
        let res = if tp.dim_mask != 0 {
            collect_dim_groups(tp, sc, &acc, spans, period_row, month_bucket, err)
        } else {
            collect_flat_group(tp, sc, &acc, spans, period_row, month_bucket, err)
        };
        scube_free(&mut acc);
        res
    }
}
pub(crate) struct CollectPeriodArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) tp: &'a0 mut TwoScopePlan,
    pub(crate) sc: *mut sift_abi::HostScope,
    pub(crate) root: *const SiftScopeL2RootC,
    pub(crate) key: i64,
    pub(crate) q: &'a1 CSiftScopeQueryNeeds,
    pub(crate) spans: &'a2 [DaySpan],
    pub(crate) period_row: u32,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(super) unsafe fn collect_period(
    CollectPeriodArgs {
        tp,
        sc,
        root,
        key,
        q,
        spans,
        period_row,
        err,
    }: CollectPeriodArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        f2s_pg_phase_visit(PV_TWO_PERIOD);
        if !tp.has_month_key {
            return collect_span_cube(CollectSpanCubeArgs {
                tp,
                sc,
                root,
                key,
                q,
                spans,
                period_row,
                month_bucket: 0,
                err,
            });
        }
        let (mut i, nmonths) = (0usize, tp.months.len());
        for &sp in spans {
            let w = window_from_days(sp, tp.cfg.time_unit);
            if w.has_lo {
                i += tp.months[i..].partition_point(|&m| m < w.first);
            }
            while i < nmonths && (!w.ranged || w.hi_max || tp.months[i] <= w.last) {
                let m = tp.months[i];
                i += 1;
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
                let Some(isect) = intersect_day_spans(spans, &[ms], SIFT_PREAGG_VQUAL_MAX_SPANS)
                else {
                    return Ok(false);
                };
                if !(collect_span_cube(CollectSpanCubeArgs {
                    tp,
                    sc,
                    root,
                    key,
                    q,
                    spans: &isect,
                    period_row,
                    month_bucket: m,
                    err,
                })?) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
