use super::abi::{CScopeStateTail, SpecView};
use super::summary_read::{LcEmitDims, build_lc_filters, lc_check_month_buckets, lc_emit_group};
use crate::f2::scope::common::{Datum, Oid, check_interrupts_rs};
use crate::scope::exec::run::core::bucket_ok;
use crate::scope::exec::run::pg::{
    cstring_to_text, datum_copy, eq2_coll, eval_expr, hash1_coll, pg_mcxt_create, pg_mcxt_delete,
    reset_expression_context, state_tail, two_slot_op,
};
use crate::shared::{CScopeSpec, SCOPE_LAYOUT_LC_STR};
use core::ptr;
use sift_f2_agg::scope::exec::{
    FoldCellsArgs, FoldPfCellsArgs, LC_ATT_ELEM_VAL_NN_BASE, LC_ATT_PF_BIN_BASE, LC_ATT_PF_DISTINCT_MEMBER,
    LC_ATT_PF_FACT_COUNT, LC_ATT_PF_VAL_BASE, LcAggAccC, LcAggDescC, LcCellC, LcFilterDescC, LcGroupKeyC,
    ListCubeExecTable, SLC_FLT_IS_NOT_NULL, SLC_FLT_ROLLUP_ARM, SLC_FLT_VAL_NOT_NULL, lc_passes_where,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::list_cube::{ListCubeReader, SiftScopeListCubeCell, SlcRangeSource};
use sift_f2_cube::list_cube_dim::{SLCD_DIM_INT_NULL, SLCD_KIND_INT};
use sift_f2_cube::list_cube_pf::SiftScopeListCubePfCell;
use sift_f2_cube::shape::{scope_day_end, scope_day_of, scope_day_start, scope_month_end, scope_month_first};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::cube::list::{
    slc_read_dim_elem_key, slc_read_dim_pf_key, slc_read_key_cells, slc_read_pf_key,
};
use std::collections::HashMap;

pub(super) type LcArmPlan = (u8, u8, u8, Vec<u8>, Vec<LcFilterDescC>);

pub(super) struct LcRunSetup {
    pub(super) gi: usize,
    pub(super) is_day: bool,
    pub(super) t_lo: i32,
    pub(super) t_hi: i32,
    pub(super) rollup_arms: Vec<(u8, u8, u8)>,
    pub(super) aggs: Vec<LcAggDescC>,
    pub(super) need_pf: bool,
    pub(super) need_elem: bool,
    pub(super) pf_str_mask: u8,
    pub(super) val_nn_vidx: Option<usize>,
}

#[inline]
pub(super) fn next_lc_scope_key<S: SlcRangeSource>(
    reader: &ListCubeReader<S>,
    bound: bool,
    keys: &[i64],
    ki: usize,
) -> Option<i64> {
    if bound { Some(keys[ki]) } else { reader.key_entry(ki as u32).ok().map(|ke| ke.scope_key) }
}

pub(super) struct EmptyLcCtx<'a> {
    pub(super) sp: &'a CScopeSpec,
    pub(super) w: &'a ScopeMonthWindowC,
    pub(super) has_overall: bool,
    pub(super) stride: usize,
}

pub(super) fn emit_empty_lc_if_needed(
    ctx: &EmptyLcCtx<'_>,
    seen_buckets: &[i32],
    mut check_bucket: impl FnMut(i32) -> Result<bool, SiftError>,
    mut emit: impl FnMut(&LcGroupKeyC, &[LcAggAccC]) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    if ctx.sp.by_key || ctx.sp.grouped_const || (ctx.sp.lc_ngroup_strs > 0 && !ctx.has_overall) {
        return Ok(true);
    }
    if !ctx.sp.by_month {
        if seen_buckets.is_empty() {
            let gk = LcGroupKeyC { scope_key: 0, bucket: 0, str_id: [-1; SCOPE_LAYOUT_LC_STR] };
            let zeros = vec![LcAggAccC::default(); ctx.stride];
            emit(&gk, &zeros)?;
        }
        return Ok(true);
    }
    if ctx.w.ranged && !ctx.w.empty {
        let zeros = vec![LcAggAccC::default(); ctx.stride];
        for m in ctx.w.first..=ctx.w.last {
            if seen_buckets.contains(&m) {
                continue;
            }
            if !check_bucket(m)? {
                return Ok(false);
            }
            let gk = LcGroupKeyC { scope_key: 0, bucket: m, str_id: [-1; SCOPE_LAYOUT_LC_STR] };
            emit(&gk, &zeros)?;
        }
    }
    Ok(true)
}

#[inline]
pub(super) fn to_lc_cell(c: SiftScopeListCubeCell) -> LcCellC {
    LcCellC {
        group_idx: c.group_idx,
        pad: [0; 3],
        month: c.month,
        str_id: c.str_id,
        elem_count: c.elem_count,
        val_count: c.val_count,
        val_sum: c.val_sum,
        val_min: c.val_min,
        val_max: c.val_max,
    }
}

pub(super) fn build_lc_arm_plans<S: SlcRangeSource>(
    sp: &CScopeSpec,
    reader: &ListCubeReader<S>,
    gi: usize,
    pf_str_mask: u8,
    rollup_arms: &[(u8, u8, u8)],
    aggs: &[LcAggDescC],
    flts: &[LcFilterDescC],
) -> (Vec<(u8, u8, u8)>, bool, bool, Vec<LcArmPlan>) {
    let spec_v = SpecView::new(sp);
    let group_strs = spec_v.lc_group_strs();
    let arms: Vec<(u8, u8, u8)> =
        if rollup_arms.is_empty() { vec![(sp.lc_group_idx, pf_str_mask, 0)] } else { rollup_arms.to_vec() };
    let has_001_arm = arms.iter().any(|&(_, m, _)| m == 0b001);
    let has_unfiltered_011_arm = arms.iter().any(|&(_, m, nn)| m == 0b011 && (nn & (1u8 << 1)) == 0);
    let has_dist_bin_agg =
        aggs.iter().any(|a| a.attno >= LC_ATT_PF_BIN_BASE && a.attno < LC_ATT_ELEM_VAL_NN_BASE && a.fclause != 0);
    let check_sub_overlap = has_001_arm && has_unfiltered_011_arm && has_dist_bin_agg;
    let skip_null_sub_dist_fact_base = has_001_arm && has_unfiltered_011_arm;
    let arm_plans = arms
        .iter()
        .map(|&(agi, amask, ann_mask)| {
            let gstrs: Vec<u8> = if rollup_arms.is_empty() {
                group_strs.to_vec()
            } else {
                group_strs.iter().map(|&gs| if gs < 3 && (amask & (1u8 << gs)) != 0 { gs } else { 255 }).collect()
            };
            let mut aflts: Vec<LcFilterDescC> = if agi == sp.lc_group_idx {
                flts.to_vec()
            } else {
                let (pg, ag) = (&reader.groups[gi], &reader.groups[usize::from(agi)]);
                flts.iter()
                    .map(|f| {
                        let mut c = *f;
                        if f.op != SLC_FLT_VAL_NOT_NULL && usize::from(f.str_idx) < usize::from(pg.nstr) {
                            let leaf = pg.str_leaf[usize::from(f.str_idx)];
                            if let Some(pos) = ag.str_leaf[..usize::from(ag.nstr)].iter().position(|&l| l == leaf) {
                                c.str_idx = pos as u8;
                            }
                        }
                        c
                    })
                    .collect()
            };
            for sidx in 0..3u8 {
                if (ann_mask & (1u8 << sidx)) != 0 {
                    aflts.push(LcFilterDescC { str_idx: sidx, op: SLC_FLT_IS_NOT_NULL, is_where: true, target_id: -1 });
                }
            }
            (agi, amask, ann_mask, gstrs, aflts)
        })
        .collect();
    (arms, check_sub_overlap, skip_null_sub_dist_fact_base, arm_plans)
}

pub(super) fn prepare_lc_run<S: SlcRangeSource>(
    sp: &CScopeSpec,
    reader: &ListCubeReader<S>,
    w: &ScopeMonthWindowC,
    inexact: &mut bool,
    fallback: &mut Option<&'static core::ffi::CStr>,
) -> Option<LcRunSetup> {
    let gi = usize::from(sp.lc_group_idx);
    let spec_v = SpecView::new(sp);
    let mut rollup_arms: Vec<(u8, u8, u8)> = Vec::new();
    for &lf in spec_v.lc_filters() {
        if lf.op == SLC_FLT_ROLLUP_ARM {
            rollup_arms.push((lf.val_idx as u8, lf.str_idx, lf.is_where));
        }
    }
    if gi >= reader.groups.len()
        || !reader.groups[gi].is_complete()
        || rollup_arms.iter().any(|&(agi, _, _)| {
            usize::from(agi) >= reader.groups.len() || !reader.groups[usize::from(agi)].is_complete()
        })
    {
        *inexact = true;
        *fallback = Some(c"list cube section is missing or incomplete");
        return None;
    }
    let is_day = reader.is_day_bucketed();
    let (t_lo, t_hi) = if w.ranged && !w.empty {
        if is_day {
            let d_lo = if w.has_lo { scope_day_of(w.lo) } else { i32::MIN };
            let d_hi = if !w.hi_max { scope_day_of(w.hi - 1) } else { i32::MAX };
            if (w.has_lo && scope_day_start(d_lo) != w.lo) || (!w.hi_max && scope_day_end(d_hi) != w.hi) {
                *inexact = true;
                *fallback = Some(c"list cube time window is not day aligned");
                return None;
            }
            (d_lo, d_hi)
        } else {
            if (w.has_lo && scope_month_first(w.first) != w.lo) || (!w.hi_max && scope_month_end(w.last) != w.hi) {
                *inexact = true;
                *fallback = Some(c"list cube time window is not calendar-month aligned");
                return None;
            }
            (w.first, w.last)
        }
    } else {
        (i32::MIN, i32::MAX)
    };
    let aggs_sl = spec_v.aggs();
    let mut aggs: Vec<LcAggDescC> = Vec::with_capacity(aggs_sl.len());
    let (mut need_pf, mut need_elem) = (false, false);
    for a in aggs_sl {
        if (LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.arg.attno) {
            need_pf = true;
        } else {
            need_elem = true;
        }
        aggs.push(LcAggDescC { kind: a.kind, attno: a.arg.attno, fclause: a.fclause });
    }
    if !need_pf && !need_elem {
        need_elem = true;
    }
    let mut pf_str_mask = 0u8;
    let mut val_nn_vidx: Option<usize> = None;
    if need_pf {
        if !is_day || !reader.has_per_fact() {
            *inexact = true;
            *fallback = Some(c"list cube per-fact section is unavailable");
            return None;
        }
        let Some(pf_groups) = reader.pf_groups() else {
            *inexact = true;
            return None;
        };
        let mut val_nn_null_mask = 0u8;
        for &lf in spec_v.lc_filters() {
            if lf.op == SLC_FLT_ROLLUP_ARM {
                continue;
            }
            if lf.op == SLC_FLT_VAL_NOT_NULL {
                let vidx = usize::from(lf.str_idx);
                if vidx >= 2 {
                    *inexact = true;
                    *fallback = Some(c"list cube per-fact value column contains NULLs");
                    return None;
                }
                let any_null = if rollup_arms.is_empty() {
                    pf_groups[gi].val_has_null[vidx] != 0
                } else {
                    rollup_arms.iter().any(|&(agi, _, _)| pf_groups[usize::from(agi)].val_has_null[vidx] != 0)
                };
                if any_null {
                    val_nn_null_mask |= 1u8 << vidx;
                }
            } else if lf.is_where != 0 && lf.str_idx < 3 {
                pf_str_mask |= 1u8 << lf.str_idx;
            }
        }
        if val_nn_null_mask != 0 {
            let single_v =
                if val_nn_null_mask.count_ones() == 1 { Some(val_nn_null_mask.trailing_zeros() as i32) } else { None };
            let all_exact = single_v.is_some_and(|v| {
                aggs.iter().all(|a| {
                    a.attno == LC_ATT_PF_VAL_BASE + v
                        || (a.attno >= LC_ATT_PF_BIN_BASE + v * 32 && a.attno < LC_ATT_PF_BIN_BASE + (v + 1) * 32)
                        || a.attno == LC_ATT_ELEM_VAL_NN_BASE + v
                        || a.attno == LC_ATT_PF_FACT_COUNT
                        || a.attno == LC_ATT_PF_DISTINCT_MEMBER
                })
            });
            if !all_exact {
                *inexact = true;
                *fallback = Some(c"list cube per-fact value column contains NULLs");
                return None;
            }
            val_nn_vidx = single_v.map(|v| v as usize);
        }
        for &gs in spec_v.lc_group_strs() {
            if gs < 3 {
                pf_str_mask |= 1u8 << gs;
            }
        }
        if !matches!(pf_str_mask, 0b000 | 0b001 | 0b011 | 0b111) {
            *inexact = true;
            *fallback = Some(c"list cube per-fact group mask is not materialized");
            return None;
        }
        for a in &aggs {
            if a.attno >= LC_ATT_PF_BIN_BASE && a.attno < LC_ATT_ELEM_VAL_NN_BASE {
                let vidx = ((a.attno - LC_ATT_PF_BIN_BASE) as usize) >> 5;
                let bins_ok = vidx < 2
                    && if rollup_arms.is_empty() {
                        pf_groups[gi].has_bins[vidx] != 0
                    } else {
                        rollup_arms.iter().all(|&(agi, _, _)| pf_groups[usize::from(agi)].has_bins[vidx] != 0)
                    };
                if !bins_ok {
                    *inexact = true;
                    *fallback = Some(c"list cube per-fact bins are unavailable");
                    return None;
                }
            }
        }
    }
    Some(LcRunSetup { gi, is_day, t_lo, t_hi, rollup_arms, aggs, need_pf, need_elem, pf_str_mask, val_nn_vidx })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fold_elem_arms(
    tab: &mut ListCubeExecTable,
    sk: i64,
    lc_cells: &[LcCellC],
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    sp: &CScopeSpec,
    grain: u32,
    arm_plans: &[LcArmPlan],
    aggs: &[LcAggDescC],
    is_day: bool,
) {
    for &(agi, _, _, ref agstrs, ref aflts) in arm_plans {
        tab.fold_cells_ex(
            FoldCellsArgs {
                scope_key: sk,
                cells: lc_cells,
                lc_group_idx: agi,
                ranged,
                first_month: t_lo,
                last_month: t_hi,
                by_key: sp.by_key,
                by_month: sp.by_month,
                grain,
                group_strs: agstrs,
                filters: aflts,
                agg_descs: aggs,
            },
            is_day,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fold_pf_arms(
    tab: &mut ListCubeExecTable,
    sk: i64,
    members: &[i64],
    cells: &[SiftScopeListCubePfCell],
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    sp: &CScopeSpec,
    grain: u32,
    check_sub_overlap: bool,
    skip_null_sub_dist_fact_base: bool,
    arm_plans: &[LcArmPlan],
    aggs: &[LcAggDescC],
    val_nn_vidx: Option<usize>,
    fallback: &mut Option<&'static core::ffi::CStr>,
) -> bool {
    for &(agi, amask, ann_mask, ref agstrs, ref aflts) in arm_plans {
        let arm_unfiltered_011 = amask == 0b011 && (ann_mask & (1u8 << 1)) == 0;
        if check_sub_overlap
            && arm_unfiltered_011
            && cells.iter().any(|c| {
                c.group_idx == agi
                    && c.str_mask == 0b011
                    && (!ranged || (c.day >= t_lo && c.day <= t_hi))
                    && c.str_id[1] < 0
                    && lc_passes_where(aflts, &c.str_id)
            })
        {
            return false;
        }
        if !tab.fold_pf_cells_ex(
            FoldPfCellsArgs {
                scope_key: sk,
                members,
                cells,
                lc_group_idx: agi,
                str_mask: amask,
                ranged,
                lo_day: t_lo,
                hi_day: t_hi,
                by_key: sp.by_key,
                by_month: sp.by_month,
                grain,
                group_strs: agstrs,
                filters: aflts,
                agg_descs: aggs,
                val_nn_vidx,
            },
            skip_null_sub_dist_fact_base && arm_unfiltered_011,
        ) {
            *fallback = Some(c"list cube per-fact value column contains NULLs");
            return false;
        }
    }
    true
}

fn raw_dim_to_datum(
    dim_kind: u8,
    raw_val: i64,
    typid: Oid,
    dim_dict: &[&[u8]],
    to_text: &mut impl FnMut(&[u8]) -> Result<Datum, SiftError>,
) -> Result<(Datum, bool), SiftError> {
    if dim_kind == SLCD_KIND_INT {
        if raw_val == SLCD_DIM_INT_NULL {
            return Ok((0, true));
        }
        Ok((sift_abi::datum::from_int(typid, raw_val), false))
    } else if raw_val < 0 || (raw_val as usize) >= dim_dict.len() {
        Ok((0, true))
    } else {
        Ok((to_text(dim_dict[raw_val as usize])?, false))
    }
}

pub(super) struct LcArmSet {
    pub(super) arms: Vec<(u8, u8, u8)>,
    pub(super) check_sub_overlap: bool,
    pub(super) skip_null_sub_dist_fact_base: bool,
    pub(super) arm_plans: Vec<LcArmPlan>,
}

pub(super) struct LcFoldEnv<'a> {
    pub(super) sp: &'a CScopeSpec,
    pub(super) w: &'a ScopeMonthWindowC,
    pub(super) time_grain: u32,
    pub(super) setup: &'a LcRunSetup,
    pub(super) arms: &'a LcArmSet,
}

pub(super) fn build_lc_arm_set<S: SlcRangeSource>(
    sp: &CScopeSpec,
    reader: &ListCubeReader<S>,
    setup: &LcRunSetup,
    flts: &[LcFilterDescC],
) -> LcArmSet {
    let (arms, check_sub_overlap, skip_null_sub_dist_fact_base, arm_plans) =
        build_lc_arm_plans(sp, reader, setup.gi, setup.pf_str_mask, &setup.rollup_arms, &setup.aggs, flts);
    LcArmSet { arms, check_sub_overlap, skip_null_sub_dist_fact_base, arm_plans }
}

pub(super) fn fold_plain_key<S: SlcRangeSource>(
    st: &mut CScopeStateTail,
    reader: &ListCubeReader<S>,
    env: &LcFoldEnv<'_>,
    tab: &mut ListCubeExecTable,
    sk: i64,
) -> bool {
    if env.setup.need_elem {
        let Ok(cells) = slc_read_key_cells(reader, sk) else {
            st.inexact = true;
            return false;
        };
        if !cells.is_empty() {
            let lc_cells: Vec<LcCellC> = cells.into_iter().map(to_lc_cell).collect();
            fold_elem_arms(
                tab,
                sk,
                &lc_cells,
                env.w.ranged,
                env.setup.t_lo,
                env.setup.t_hi,
                env.sp,
                env.time_grain,
                &env.arms.arm_plans,
                &env.setup.aggs,
                env.setup.is_day,
            );
        }
    }
    if env.setup.need_pf {
        let Ok(pf_opt) = slc_read_pf_key(reader, sk) else {
            st.inexact = true;
            return false;
        };
        if let Some(pk) = pf_opt {
            let mut fb = None;
            let ok = fold_pf_arms(
                tab,
                sk,
                &pk.members,
                &pk.cells,
                env.w.ranged,
                env.setup.t_lo,
                env.setup.t_hi,
                env.sp,
                env.time_grain,
                env.arms.check_sub_overlap,
                env.arms.skip_null_sub_dist_fact_base,
                &env.arms.arm_plans,
                &env.setup.aggs,
                env.setup.val_nn_vidx,
                &mut fb,
            );
            if let Some(msg) = fb {
                st.fallback = msg.as_ptr();
            }
            if !ok {
                st.inexact = true;
                return false;
            }
        }
    }
    true
}

pub(super) struct LcDimTarget {
    pub(super) dim_idx: u8,
    pub(super) dim_kind: u8,
    pub(super) out_type: Oid,
    pub(super) is_derived: bool,
    pub(super) dim_dict_owned: Vec<Vec<u8>>,
}

pub(super) struct LcDimFoldEnv<'a> {
    pub(super) base: LcFoldEnv<'a>,
    pub(super) target_dim_idx: u8,
    pub(super) dim_kind: u8,
    pub(super) dim_dict: &'a [&'a [u8]],
}

pub(super) enum DimValMapper<'a> {
    Plain {
        dim_kind: u8,
        out_type: Oid,
        dim_dict: &'a [&'a [u8]],
        raw_to_id: HashMap<i64, usize>,
        id_to_raw: Vec<i64>,
    },
    Derived {
        raw_to_id: HashMap<i64, usize>,
        outputs: Vec<(Datum, bool)>,
        hash_buckets: HashMap<u32, Vec<usize>>,
        null_id: Option<usize>,
    },
}

impl<'a> DimValMapper<'a> {
    pub(super) fn new(target: &LcDimTarget, dim_dict: &'a [&'a [u8]]) -> Self {
        if target.is_derived {
            Self::Derived {
                raw_to_id: HashMap::new(),
                outputs: Vec::new(),
                hash_buckets: HashMap::new(),
                null_id: None,
            }
        } else {
            Self::Plain {
                dim_kind: target.dim_kind,
                out_type: target.out_type,
                dim_dict,
                raw_to_id: HashMap::new(),
                id_to_raw: Vec::new(),
            }
        }
    }

    fn map_raw(
        &mut self,
        raw_val: i64,
        mut eval_derived: impl FnMut(i64) -> Result<(Datum, bool), SiftError>,
        mut hash_datum: impl FnMut(Datum) -> Result<u32, SiftError>,
        mut eq_datum: impl FnMut(Datum, Datum) -> Result<bool, SiftError>,
    ) -> Result<usize, SiftError> {
        match self {
            Self::Plain { raw_to_id, id_to_raw, .. } => {
                if let Some(&id) = raw_to_id.get(&raw_val) {
                    return Ok(id);
                }
                let id = id_to_raw.len();
                id_to_raw.push(raw_val);
                raw_to_id.insert(raw_val, id);
                Ok(id)
            }
            Self::Derived { raw_to_id, outputs, hash_buckets, null_id } => {
                if let Some(&id) = raw_to_id.get(&raw_val) {
                    return Ok(id);
                }
                let (res, isnull) = eval_derived(raw_val)?;
                let id = if isnull {
                    if let Some(nid) = *null_id {
                        nid
                    } else {
                        let nid = outputs.len();
                        outputs.push((0, true));
                        *null_id = Some(nid);
                        nid
                    }
                } else {
                    let h = hash_datum(res)?;
                    let bucket = hash_buckets.entry(h).or_default();
                    let mut found = None;
                    for &cand_id in bucket.iter() {
                        let (cd, cn) = outputs[cand_id];
                        if !cn && eq_datum(cd, res)? {
                            found = Some(cand_id);
                            break;
                        }
                    }
                    if let Some(cid) = found {
                        cid
                    } else {
                        let cid = outputs.len();
                        outputs.push((res, false));
                        bucket.push(cid);
                        cid
                    }
                };
                raw_to_id.insert(raw_val, id);
                Ok(id)
            }
        }
    }

    pub(super) fn emit_datum(
        &self,
        eval_id: usize,
        to_text: &mut impl FnMut(&[u8]) -> Result<Datum, SiftError>,
    ) -> Result<(Datum, bool), SiftError> {
        match self {
            Self::Plain { dim_kind, out_type, dim_dict, id_to_raw, .. } => {
                raw_dim_to_datum(*dim_kind, id_to_raw[eval_id], *out_type, dim_dict, to_text)
            }
            Self::Derived { outputs, .. } => Ok(outputs[eval_id]),
        }
    }
}

pub(super) unsafe fn prepare_lc_dim_target<S: SlcRangeSource>(
    st: &mut CScopeStateTail,
    sp: &CScopeSpec,
    reader: &ListCubeReader<S>,
) -> Option<LcDimTarget> {
    unsafe {
        if sp.ngroup_dims != 1 || sp.dim_groups.is_null() {
            st.inexact = true;
            st.fallback = c"list cube dim requires a single scope dimension".as_ptr();
            return None;
        }
        if !reader.is_day_bucketed() || !reader.has_dim() {
            st.inexact = true;
            st.fallback = c"list cube dim section is unavailable".as_ptr();
            return None;
        }
        let dg = *sp.dim_groups;
        if dg.join != -1 && dg.join != -2 {
            st.inexact = true;
            st.fallback = c"list cube dim join is unsupported".as_ptr();
            return None;
        }
        let Some(dim_desc) =
            reader.dim_descs().and_then(|ds| ds.iter().find(|d| i32::from(d.dim_idx) == dg.dim)).copied()
        else {
            st.inexact = true;
            st.fallback = c"list cube dim descriptor is missing".as_ptr();
            return None;
        };
        if !dim_desc.is_complete() {
            st.inexact = true;
            st.fallback = c"list cube dim descriptor is incomplete".as_ptr();
            return None;
        }
        if dg.join == -2 && (st.dim_ext.derived.is_null() || st.dim_ext.groups.is_null()) {
            st.inexact = true;
            st.fallback = c"list cube derived dim state not initialized".as_ptr();
            return None;
        }
        let Ok(dim_dict_owned) = reader.read_dim_dict() else {
            st.inexact = true;
            return None;
        };
        Some(LcDimTarget {
            dim_idx: dim_desc.dim_idx,
            dim_kind: dim_desc.dim_kind,
            out_type: dg.r#type,
            is_derived: dg.join == -2,
            dim_dict_owned,
        })
    }
}

pub(super) unsafe fn fold_dim_key<S: SlcRangeSource>(
    st: &mut CScopeStateTail,
    reader: &ListCubeReader<S>,
    env: &LcDimFoldEnv<'_>,
    mapper: &mut DimValMapper<'_>,
    tables: &mut Vec<ListCubeExecTable>,
    sk: i64,
) -> Result<bool, SiftError> {
    unsafe {
        let stride = env.base.setup.aggs.len().max(1);
        let mut to_text = |s: &[u8]| cstring_to_text(s.as_ptr().cast(), s.len() as i32);
        let mut map_dim_val = |mapper: &mut DimValMapper<'_>, raw_val: i64| -> Result<usize, SiftError> {
            mapper.map_raw(
                raw_val,
                |rv| {
                    let (dd, grp) = (&*st.dim_ext.derived, &*st.dim_ext.groups);
                    two_slot_op(dd.slot.cast(), -1, 0, 0)?;
                    for &inp in crate::guard::opt_slice(dd.inputs, dd.ninputs.max(0) as usize) {
                        let (val, n) = raw_dim_to_datum(env.dim_kind, rv, inp.in_type, env.dim_dict, &mut to_text)?;
                        if !n {
                            two_slot_op(dd.slot.cast(), inp.dim, 0, val as i64)?;
                        }
                    }
                    two_slot_op(dd.slot.cast(), 0, 1, 0)?;
                    let (mut res, isnull) = eval_expr(dd.state.cast(), dd.ectx.cast())?;
                    if !isnull && !grp.typbyval {
                        res = datum_copy(res, false, grp.typlen)?.0;
                    }
                    reset_expression_context(dd.ectx.cast());
                    Ok((res, isnull))
                },
                |d| {
                    let grp = &*st.dim_ext.groups;
                    hash1_coll(grp.hash.cast(), grp.coll, d)
                },
                |a, b| {
                    let grp = &*st.dim_ext.groups;
                    eq2_coll(grp.eq.cast(), grp.coll, a, b)
                },
            )
        };
        if env.base.setup.need_elem {
            let Ok(cells) = slc_read_dim_elem_key(reader, sk) else {
                st.inexact = true;
                return Ok(false);
            };
            let mut by_eval: HashMap<usize, Vec<LcCellC>> = HashMap::new();
            for dc in cells {
                if dc.dim_idx == env.target_dim_idx {
                    let eval_id = map_dim_val(mapper, dc.dim_val)?;
                    by_eval.entry(eval_id).or_default().push(to_lc_cell(dc.cell));
                }
            }
            for (eval_id, lc_cells) in by_eval {
                while tables.len() <= eval_id {
                    tables.push(ListCubeExecTable::new(stride));
                }
                fold_elem_arms(
                    &mut tables[eval_id],
                    sk,
                    &lc_cells,
                    env.base.w.ranged,
                    env.base.setup.t_lo,
                    env.base.setup.t_hi,
                    env.base.sp,
                    env.base.time_grain,
                    &env.base.arms.arm_plans,
                    &env.base.setup.aggs,
                    true,
                );
            }
        }
        if env.base.setup.need_pf {
            let Ok(pf_opt) = slc_read_dim_pf_key(reader, sk) else {
                st.inexact = true;
                return Ok(false);
            };
            if let Some(pk) = pf_opt {
                let mut by_eval: HashMap<usize, Vec<SiftScopeListCubePfCell>> = HashMap::new();
                for dc in pk.cells {
                    if dc.dim_idx == env.target_dim_idx {
                        let eval_id = map_dim_val(mapper, dc.dim_val)?;
                        by_eval.entry(eval_id).or_default().push(dc.cell);
                    }
                }
                for (eval_id, pf_cells) in by_eval {
                    while tables.len() <= eval_id {
                        tables.push(ListCubeExecTable::new(stride));
                    }
                    let mut fb = None;
                    let ok = fold_pf_arms(
                        &mut tables[eval_id],
                        sk,
                        &pk.members,
                        &pf_cells,
                        env.base.w.ranged,
                        env.base.setup.t_lo,
                        env.base.setup.t_hi,
                        env.base.sp,
                        env.base.time_grain,
                        env.base.arms.check_sub_overlap,
                        env.base.arms.skip_null_sub_dist_fact_base,
                        &env.base.arms.arm_plans,
                        &env.base.setup.aggs,
                        env.base.setup.val_nn_vidx,
                        &mut fb,
                    );
                    if let Some(msg) = fb {
                        st.fallback = msg.as_ptr();
                    }
                    if !ok {
                        st.inexact = true;
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
}

pub(super) struct LcDimEmitCtx<'a> {
    pub(super) dict: &'a [&'a [u8]],
    pub(super) stride: usize,
    pub(super) lookup_vals: &'a [Datum],
    pub(super) lookup_nulls: &'a [bool],
}

pub(super) unsafe fn emit_dim_tables(
    st_ptr: *mut sift_abi::PgCustomScanState,
    tables: &[ListCubeExecTable],
    mapper: &DimValMapper<'_>,
    ctx: &LcDimEmitCtx<'_>,
    seen_buckets: &mut Vec<i32>,
) -> Result<(), SiftError> {
    let mut to_text = |s: &[u8]| unsafe { cstring_to_text(s.as_ptr().cast(), s.len() as i32) };
    for (eval_id, tab) in tables.iter().enumerate() {
        if tab.keys.is_empty() {
            continue;
        }
        let dim_out = mapper.emit_datum(eval_id, &mut to_text)?;
        for (i, gk) in tab.keys.iter().enumerate() {
            let dm = tab.distinct_members.get(i).map_or(0, |s| s.len() as u64);
            unsafe {
                lc_emit_group(
                    st_ptr,
                    gk,
                    &tab.aggs[i * ctx.stride..(i + 1) * ctx.stride],
                    dm,
                    false,
                    ctx.dict,
                    LcEmitDims { dim_out: Some(dim_out), lookup_vals: ctx.lookup_vals, lookup_nulls: ctx.lookup_nulls },
                )?;
            }
            seen_buckets.push(gk.bucket);
        }
    }
    Ok(())
}

pub(super) fn prepare_lc_run_and_dict<S: SlcRangeSource>(
    st: &mut CScopeStateTail,
    sp: &CScopeSpec,
    reader: &ListCubeReader<S>,
    w: &ScopeMonthWindowC,
) -> Option<(LcRunSetup, Vec<Vec<u8>>)> {
    let mut fb = None;
    let setup_opt = prepare_lc_run(sp, reader, w, &mut st.inexact, &mut fb);
    if let Some(msg) = fb {
        st.fallback = msg.as_ptr();
    }
    let setup = setup_opt?;
    let Ok(dict_owned) = reader.read_dict() else {
        st.inexact = true;
        return None;
    };
    Some((setup, dict_owned))
}

pub(super) fn list_cube_dim_run<S: SlcRangeSource>(
    st_ref: &mut sift_abi::PgCustomScanState,
    reader: &ListCubeReader<S>,
    w: &ScopeMonthWindowC,
    keys: &[i64],
    clean: bool,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        if !clean && !w.empty {
            st.inexact = true;
            st.fallback = c"list cube dim requires clean summary".as_ptr();
            return Ok(false);
        }
        let Some(target) = prepare_lc_dim_target(st, sp, reader) else {
            return Ok(false);
        };
        let Some((setup, dict_owned)) = prepare_lc_run_and_dict(st, sp, reader, w) else {
            return Ok(false);
        };
        let dict: Vec<&[u8]> = dict_owned.iter().map(Vec::as_slice).collect();
        let dim_dict: Vec<&[u8]> = target.dim_dict_owned.iter().map(Vec::as_slice).collect();

        let bound = sp.key_given || sp.key_rel;
        let stride = setup.aggs.len().max(1);
        let work_cx = pg_mcxt_create(ptr::null_mut(), c"sift scope list cube dim run".as_ptr())?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx);
        let res = (|| -> Result<bool, SiftError> {
            let flts = build_lc_filters(sp, &dict);
            let arm_set = build_lc_arm_set(sp, reader, &setup, &flts);
            let env = LcDimFoldEnv {
                base: LcFoldEnv { sp, w, time_grain: st.time_grain, setup: &setup, arms: &arm_set },
                target_dim_idx: target.dim_idx,
                dim_kind: target.dim_kind,
                dim_dict: &dim_dict,
            };
            let mut mapper = DimValMapper::new(&target, &dim_dict);
            let mut tables: Vec<ListCubeExecTable> = Vec::new();
            if !w.empty {
                let niter = if bound { keys.len() } else { reader.hdr.nkeys as usize };
                for ki in 0..niter {
                    check_interrupts_rs()?;
                    let Some(sk) = next_lc_scope_key(reader, bound, keys, ki) else {
                        st.inexact = true;
                        return Ok(false);
                    };
                    st.keys_read += 1;
                    if !fold_dim_key(st, reader, &env, &mut mapper, &mut tables, sk)? {
                        return Ok(false);
                    }
                }
            }
            for tab in &tables {
                if !lc_check_month_buckets(sp.by_month, &tab.keys, |b| bucket_ok(sp, st.time_grain, b))? {
                    st.inexact = true;
                    return Ok(false);
                }
            }
            let mut seen_buckets: Vec<i32> = Vec::new();
            emit_dim_tables(
                st_ptr,
                &tables,
                &mapper,
                &LcDimEmitCtx { dict: &dict, stride, lookup_vals: &[], lookup_nulls: &[] },
                &mut seen_buckets,
            )?;
            let ok = emit_empty_lc_if_needed(
                &EmptyLcCtx { sp, w, has_overall: arm_set.arms.iter().any(|&(_, m, _)| m == 0), stride },
                &seen_buckets,
                |b| bucket_ok(sp, st.time_grain, b),
                |gk, zeros| {
                    lc_emit_group(
                        st_ptr,
                        gk,
                        zeros,
                        0,
                        true,
                        &dict,
                        LcEmitDims { dim_out: Some((0, true)), ..Default::default() },
                    )
                },
            )?;
            st.inexact |= !ok;
            Ok(ok)
        })();
        drop(_mcxt);
        pg_mcxt_delete(work_cx);
        res
    }
}
