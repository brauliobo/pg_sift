use super::two_level_lookup::{
    LookupRels, detect_lookup_rels, match_lookup_case_str, pairs_joined_for_lookup, verify_lookup_entity_join,
    verify_lookup_not_null_filter,
};
use super::two_level_outer::walk_outer_expr;
use super::two_level_periods::compile_union_period_quals;
use super::{lc_prepare_schema_ex, lc_var_col_idx, with_lc_host};
use crate::plan::abi::scope::{
    CScopeListCubeFilter, CScopePlan, CSiftScopeOpsPrefix, SCOPE_LAYOUT_LC_STR, SCOPE_MAX_LC_FILTERS_C,
};
use crate::plan::scope::compile::{KIND_LC_STR, compile_fact_quals_rs, scope_col_slot};
use crate::plan::scope::keys_cube::keys::key_filter;
use crate::plan::scope::lookup_map::map_each::{fn_rel_isolated, fn_rel_path};
use crate::plan::scope::match_driver::{
    sift_agg_scope_folded_semi, sift_agg_scope_matches, sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok,
};
use crate::plan::scope::periods::cover::{cover_ext, outer_join, semi_ok, table_col_is_unique};
use crate::plan::scope::periods::window::month_group;
use crate::plan::scope::periods::{period_col, periods_begin};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, exec, nodes};
use crate::plan::scope::pg_leaf::{
    PgScopeHost, TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, list_len, list_make1, list_nth,
    pg_alloc_typed, rel_at, rte_fetch, strip_relabel,
};
use crate::plan::scope::plan_driver::{
    reset_plan_spec, sift_rs_scope_plan_add_col, sift_rs_scope_plan_order_target_plan,
};
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col, plan_pairs_groups_ok};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT};
use sift_host::SiftError;
use sift_scope_plan::spec::SCOPE_COL_MONTH;
use sift_vec::scope_plan::cover_engine::run_cover_semi;
use sift_vec::scope_plan::cube_dim_engine::lc_assign_group_slot;

pub(super) const ST_VAR: u64 = 1;
pub(super) const ST_CONST: u64 = 2;
pub(super) const ST_OPEXPR: u64 = 3;
pub(super) const ST_NULLTEST: u64 = 6;
pub(super) const ST_AGGREF: u64 = 21;
pub(super) const ST_SETOP: u64 = 48;
pub(super) const RTE_KIND_SUBQUERY: u64 = 2;
pub(super) const AP_RTE_CTE: u64 = 3;
pub(super) const AP_RTE_RELATION: u64 = 5;

pub(super) use sift_f2_agg::scope::exec::{SLC_FLT_ROLLUP_ARM, SLC_FLT_VAL_NOT_NULL};
pub(super) use sift_vec::scope_plan::{ST_BOOLEXPR, ST_RTREF};
pub(super) const KIND_PERIOD: i32 = 4;

#[inline]
pub(super) fn ptr_addr<T>(p: *const T) -> u64 {
    p.addr() as u64
}

#[inline]
pub(super) fn addr_ptr<T>(a: u64) -> *mut T {
    core::ptr::with_exposed_provenance_mut(a as usize)
}

#[derive(Copy, Clone, Debug)]
pub(super) enum InnerCol {
    Other,
    FactId,
    MemberId,
    LcStr(u8),
    Period(i32),
    Month,
    FactAvg(u8),
    ElemCount { fclause: i32 },
    Const(u64),
    FactDim(i32),
    MemberDim(usize),
}

pub(super) fn query_plain_agg_shape(root: *mut sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    let r = scope_pg::planner_query(root.cast())?;
    if r.0.is_null() {
        return Ok(false);
    }
    let feat = scope_pg::query_features(r.0)?;
    let clauses = scope_pg::query_clauses(r.0)?;
    let lim = scope_pg::query_limits(r.0)?;
    // Disallow window funcs (bit 1), SRFs (bit 2), RLS (bit 3), distinctOn (bit 4),
    // modifying CTE (bit 6), groupingSets, distinctClause, setOperations, havingQual,
    // limit/offset, rowMarks.
    if (feat.0 & ((1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6))) != 0
        || feat.2 != 0
        || feat.3 != 0
        || !clauses.0.is_null()
        || !clauses.2.is_null()
        || lim.0 != 0
        || lim.1 != 0
        || lim.3 != 0
    {
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn resolve_sub_var(expr: u64, sub_rti: u64, cols: &[InnerCol]) -> Result<Option<InnerCol>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != 1 {
        return Ok(None);
    }
    let v0 = scope_pg::variable(bare, 0)?;
    let att = v0[1] as i16 as i32;
    if v0[0] != sub_rti || v0[2] != 0 || att < 1 || (att as usize) > cols.len() {
        return Ok(None);
    }
    Ok(Some(cols[(att - 1) as usize]))
}

pub(super) fn compile_lc_pred_on(p: *mut CScopePlan, pred: u64, is_where: bool) -> Result<Option<i32>, SiftError> {
    // Check `en.val IS NOT NULL` for WHERE predicates first.
    if is_where {
        let (t, n) = strip_relabel(pred)?;
        if t == ST_NULLTEST {
            let nt = nodes::nulltest_arg_fields(n)?;
            // nt.1 == 1 => IS_NOT_NULL, nt.2 == 0 => !argisrow
            if nt.1 == 1
                && nt.2 == 0
                && let Some(vidx) = lc_var_col_idx(p, addr_ptr(nt.0), true)?
            {
                let pl = unsafe { &mut *p };
                if usize::from(pl.spec.lc_nfilters) >= SCOPE_MAX_LC_FILTERS_C {
                    return Ok(None);
                }
                let fidx = pl.spec.lc_nfilters as usize;
                pl.spec.lc_filters[fidx] =
                    CScopeListCubeFilter { str_idx: vidx as u8, op: SLC_FLT_VAL_NOT_NULL, is_where: 1, val_idx: -1 };
                pl.spec.lc_nfilters += 1;
                return Ok(Some(fidx as i32));
            }
        }
    }
    with_lc_host(|h| sift_vec::scope_plan::cube_dim_engine::run_compile_lc_pred_pub(h, ptr_addr(p), pred, is_where))
}

pub(super) fn query_plain_select_shape(parse: *mut sift_abi::PgNode, reject_sublinks: bool) -> Result<bool, SiftError> {
    if parse.is_null() {
        return Ok(false);
    }
    let feat = scope_pg::query_features(parse)?;
    let clauses = scope_pg::query_clauses(parse)?;
    let lim = scope_pg::query_limits(parse)?;
    let mut mask: u64 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6);
    if reject_sublinks {
        mask |= 1 << 5;
    }
    Ok((feat.0 & mask) == 0
        && feat.1 == 0
        && feat.2 == 0
        && feat.3 == 0
        && clauses.0.is_null()
        && clauses.1.is_null()
        && clauses.2.is_null()
        && lim.0 == 0
        && lim.1 == 0
        && lim.3 == 0)
}

pub(super) fn strip_oj_relids(root: *mut sift_abi::HostPlannerInfo, raw: u64) -> Result<u64, SiftError> {
    let mut out = bms_copy(raw)?;
    for r in unsafe { sift_pg_base::pg::ast::bms_iter(raw as *const _) } {
        if rel_at(root.cast(), r)?.is_null() {
            out = bms_del(out, r)?;
        }
    }
    Ok(out)
}

pub(super) fn resolve_inner_folded(
    tc: &TryAuxCtx,
    subroot: *mut sift_abi::HostPlannerInfo,
    inner_base: u64,
) -> Result<(u32, i16), SiftError> {
    let mut inner_folded = sift_agg_scope_folded_semi(subroot, addr_ptr(inner_base));
    let mut inner_folded_att = 0i16;
    let has_exec = exec::host_operation(exec::HostOperation::Scope, tc.scope.cast_mut(), 4, [])?[0] != 0;
    if inner_folded == 0 && has_exec {
        let h = PgScopeHost::new(&cover_ext);
        let (best, att) = run_cover_semi(&h, ptr_addr(subroot), inner_base)?;
        inner_folded = best;
        inner_folded_att = att;
    }
    Ok((inner_folded, inner_folded_att))
}

pub(super) fn cand_has_unsupported_features(cand: &CScopePlan) -> bool {
    cand.spec.has_dim_usage
        || cand.spec.ndim_filters > 0
        || cand.spec.ngroup_dims > 0
        || cand.spec.ndim_joins > 0
        || cand.spec.by_member
        || cand.spec.by_key
        || cand.spec.nlookups > 0
        || cand.spec.nbin_bands > 0
        || cand.spec.nkey_rel_groups > 0
        || cand.spec.month_shifted
        || cand.spec.map_each
}

pub(super) unsafe fn classify_inner_aggref(
    p: *mut CScopePlan,
    bare: u64,
    fid: u64,
    id_attno: i16,
    id_notnull: bool,
    val_nn_mask: u8,
) -> Result<Option<InnerCol>, SiftError> {
    let af = nodes::aggref_args_fields(addr_ptr(bare))?;
    if (af.3 & 3) != 0 {
        return Ok(None);
    }
    let mut fclause = 0i32;
    if af.1 != 0 {
        let Some(fidx) = compile_lc_pred_on(p, af.1, false)? else {
            return Ok(None);
        };
        fclause = 1 + fidx;
    }
    if (af.3 & 4) != 0 {
        return Ok(Some(InnerCol::ElemCount { fclause }));
    }
    if list_len(af.0)? != 1 {
        return Ok(None);
    }
    let ak = cat::tail::unfiltered_aggregate_kind(addr_ptr(bare))?;
    if ak.0 == 0 {
        return Ok(None);
    }
    let kind = ak.1 as u32;
    let arg = nodes::target_entry_fields(list_nth(af.0, 0)?)?.0;
    if kind == SAGG_AVG && fclause == 0 {
        if let Some(vidx) = lc_var_col_idx(p, addr_ptr(arg), true)? {
            return Ok(Some(InnerCol::FactAvg(vidx as u8)));
        }
    } else if kind == SAGG_COUNT {
        let (at, abare) = strip_relabel(arg)?;
        if at == ST_VAR {
            let v0 = scope_pg::variable(abare, 0)?;
            let att = v0[1] as i16;
            if v0[0] == fid && v0[2] == 0 && att == id_attno && id_notnull {
                return Ok(Some(InnerCol::ElemCount { fclause }));
            }
        }
        if let Some(vidx) = lc_var_col_idx(p, addr_ptr(arg), true)?
            && (val_nn_mask & (1u8 << (vidx as u8))) != 0
        {
            return Ok(Some(InnerCol::ElemCount { fclause }));
        }
    }
    Ok(None)
}

pub(super) fn union_period_col(period_relid: u64, expr: u64, atts: &mut Vec<i16>) -> Result<i32, SiftError> {
    if period_relid == 0 {
        return Ok(0);
    }
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_VAR {
        return Ok(0);
    }
    let v0 = scope_pg::variable(bare, 0)?;
    let att = v0[1] as i16;
    if v0[0] != period_relid || v0[2] != 0 || att <= 0 {
        return Ok(0);
    }
    let idx = if let Some(pos) = atts.iter().position(|&a| a == att) {
        pos as i32
    } else {
        let pos = atts.len() as i32;
        atts.push(att);
        pos
    };
    Ok(scope_col_slot(KIND_PERIOD, idx))
}

pub(super) fn compile_lc_br_quals(
    cand: &mut CScopePlan,
    lc_rel: *mut sift_abi::PgNode,
    mut str_nn_out: Option<&mut u8>,
) -> Result<Option<u8>, SiftError> {
    let lc_br = scope_pg::relation_base(lc_rel)?.1;
    let mut val_nn_mask = 0u8;
    for item in crate::plan::scope::pg_leaf::list_ptrs(lc_br) {
        let ri = nodes::restrict_info_fields(item)?;
        if ri.1 != 0 {
            return Ok(None);
        }
        let Some(fidx) = compile_lc_pred_on(cand, ri.0, true)? else {
            return Ok(None);
        };
        let flt = cand.spec.lc_filters[fidx as usize];
        if flt.op == SLC_FLT_VAL_NOT_NULL {
            val_nn_mask |= 1u8 << flt.str_idx;
        } else if let Some(ref mut sm) = str_nn_out
            && flt.op == sift_f2_agg::scope::exec::SLC_FLT_IS_NOT_NULL
            && flt.is_where != 0
            && flt.str_idx < 3
        {
            **sm |= 1u8 << flt.str_idx;
        }
    }
    Ok(Some(val_nn_mask))
}

pub(super) fn match_fact_id_or_member_var(
    cand: &CScopePlan,
    expr: u64,
    fid: u64,
    fact_relid: u32,
    fnn: u64,
    id_attno: &mut i16,
    id_notnull: &mut bool,
) -> Result<bool, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_VAR {
        return Ok(false);
    }
    let v0 = scope_pg::variable(bare, 0)?;
    let att = v0[1] as i16;
    if v0[0] != fid || v0[2] != 0 || att <= 0 {
        return Ok(false);
    }
    if index_col(cand, addr_ptr(bare))? == cand.layout.member_col || att == fact_attno(cand, cand.layout.member_col)? {
        return Ok(true);
    }
    if table_col_is_unique(fact_relid, att)? {
        *id_attno = att;
        *id_notnull = bms_is_member(i32::from(att), fnn)?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn lc_where_str_mask(cand: &CScopePlan) -> u8 {
    let mut where_mask = 0u8;
    for f in 0..usize::from(cand.spec.lc_nfilters) {
        let flt = cand.spec.lc_filters[f];
        if flt.is_where != 0 && flt.op != SLC_FLT_VAL_NOT_NULL && flt.op != SLC_FLT_ROLLUP_ARM && flt.str_idx < 3 {
            where_mask |= 1u8 << flt.str_idx;
        }
    }
    where_mask
}

pub(super) fn emit_two_level_cand(
    tc: &TryAuxCtx,
    cand: &mut CScopePlan,
    out_exprs: u64,
    close_scope: bool,
) -> Result<(), SiftError> {
    unsafe {
        cand.root = tc.root;
        sift_rs_scope_plan_order_target_plan(cand, addr_ptr(out_exprs))?;
        let copy = pg_alloc_typed::<CScopePlan>(1, false)?;
        sift_pg_base::guard::copy_opt(cand, copy, 1);
        let res = add_path_parts(list_make1(ptr_addr(copy.cast::<c_void>()))?, tc.input_rel, tc.out, tc.extra);
        if close_scope {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut *cand).cast());
        }
        res
    }
}

unsafe fn compile_inner_spec(
    p: *mut CScopePlan,
    subroot: *mut sift_abi::HostPlannerInfo,
    lookup: Option<LookupRels>,
    union_period_relid: u64,
    union_period_atts: &mut Vec<i16>,
    id_attno_out: &mut i16,
    inner_mask_out: &mut u8,
    val_nn_mask_out: &mut u8,
    cols_out: &mut Vec<InnerCol>,
    fact_dim_out: &mut Option<super::two_level_dim::FactDimMatch>,
) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        let Some(matched) = lc_prepare_schema_ex(p, lookup.is_some(), true)? else {
            return Ok(false);
        };
        let fid = scope_pg::relation_base(pl.fact.cast())?.0;
        if let Some(lk) = lookup
            && (!verify_lookup_entity_join(subroot, fid as i32, lk)? || !verify_lookup_not_null_filter(p, fid, lk)?)
        {
            return Ok(false);
        }
        // Check lc_rel baserestrictinfo.
        let lc_rel = pl.lc_rel.cast();
        let Some(val_nn_mask) = compile_lc_br_quals(pl, lc_rel, None)? else {
            return Ok(false);
        };
        pl.spec.list_cube = true;
        pl.spec.lc_group_idx = matched as u8;

        // Inspect inner GROUP BY: require unique fact ID + optional member_id + lc string cols.
        let r6 = scope_pg::planner_query(subroot.cast())?;
        let tlist = scope_pg::query_shape(r6.0)?[3];
        let ng = list_len(ptr_addr(r6.2))?;
        if ng == 0 {
            return Ok(false);
        }
        let fact_relid = scope_pg::range_relation(rte_fetch(subroot.cast(), fid as u32)?)?.0 as u32;
        let fnn = scope_pg::relation_paths(pl.fact.cast())?.2;
        let mut id_attno = 0i16;
        let mut id_notnull = false;
        let mut inner_mask = 0u8;
        let mut fact_dim: Option<super::two_level_dim::FactDimMatch> = None;
        for i in 0..ng {
            let expr = cat::sort_expression(list_nth(ptr_addr(r6.2), i)?, tlist)?;
            if let Some(lk) = lookup {
                if let Some(sidx) = match_lookup_case_str(p, ptr_addr(expr), fid, lk.lmap_rti as u64)? {
                    inner_mask |= 1u8 << sidx;
                    continue;
                }
            } else if let Some(sidx) = lc_var_col_idx(p, expr, false)? {
                inner_mask |= 1u8 << (sidx as u8);
                continue;
            }
            if !pl.period_rel.is_null() && period_col(p, expr)? != 0 {
                continue;
            }
            if union_period_col(union_period_relid, ptr_addr(expr), union_period_atts)? != 0 {
                continue;
            }
            if month_group(pl, expr)? {
                continue;
            }
            if match_fact_id_or_member_var(pl, ptr_addr(expr), fid, fact_relid, fnn, &mut id_attno, &mut id_notnull)? {
                continue;
            }
            if let Some(fd) = super::two_level_dim::match_fact_dim_expr(pl, ptr_addr(expr))? {
                if fact_dim.is_none() {
                    fact_dim = Some(fd);
                    continue;
                }
                if super::two_level_dim::fact_dim_compatible(fact_dim.as_ref(), Some(&fd))? {
                    continue;
                }
            }
            return Ok(false);
        }
        if id_attno <= 0 || !matches!(inner_mask, 0b000 | 0b001 | 0b011 | 0b111) {
            return Ok(false);
        }

        // Classify inner targetList entries.
        let nt = list_len(tlist)?;
        cols_out.clear();
        cols_out.resize(nt as usize, InnerCol::Other);
        for i in 0..nt {
            let te = list_nth(tlist, i)?;
            let tf = nodes::target_entry_fields(te)?;
            if tf.1 != 0 {
                continue; // resjunk
            }
            let resno = (i as usize) + 1;
            let e = tf.0;
            if let Some(lk) = lookup {
                if let Some(sidx) = match_lookup_case_str(p, e, fid, lk.lmap_rti as u64)? {
                    cols_out[resno - 1] = InnerCol::LcStr(sidx);
                    continue;
                }
            } else if let Some(sidx) = lc_var_col_idx(p, addr_ptr(e), false)? {
                cols_out[resno - 1] = InnerCol::LcStr(sidx as u8);
                continue;
            }
            if !pl.period_rel.is_null() {
                let pcol = period_col(p, addr_ptr(e))?;
                if pcol != 0 {
                    cols_out[resno - 1] = InnerCol::Period(pcol);
                    continue;
                }
            }
            if union_period_relid != 0 {
                let pcol = union_period_col(union_period_relid, e, union_period_atts)?;
                if pcol != 0 {
                    cols_out[resno - 1] = InnerCol::Period(pcol);
                    continue;
                }
            }
            if month_group(pl, addr_ptr(e))? {
                cols_out[resno - 1] = InnerCol::Month;
                continue;
            }
            let (t, bare) = strip_relabel(e)?;
            if t == 1 {
                let v0 = scope_pg::variable(bare, 0)?;
                let att = v0[1] as i16;
                if v0[0] == fid && v0[2] == 0 {
                    if att == id_attno {
                        cols_out[resno - 1] = InnerCol::FactId;
                        continue;
                    } else if index_col(p, addr_ptr(bare))? == pl.layout.member_col
                        || att == fact_attno(p, pl.layout.member_col)?
                    {
                        cols_out[resno - 1] = InnerCol::MemberId;
                        continue;
                    }
                }
            }
            if t != ST_AGGREF
                && let Some(fd) = super::two_level_dim::match_fact_dim_expr(pl, e)?
            {
                if fact_dim.is_none() {
                    fact_dim = Some(fd);
                    cols_out[resno - 1] = InnerCol::FactDim(fd.dim_idx);
                    continue;
                }
                if super::two_level_dim::fact_dim_compatible(fact_dim.as_ref(), Some(&fd))? {
                    cols_out[resno - 1] = InnerCol::FactDim(fd.dim_idx);
                    continue;
                }
            }
            if t == ST_AGGREF
                && let Some(ic) = classify_inner_aggref(p, bare, fid, id_attno, id_notnull, val_nn_mask)?
            {
                cols_out[resno - 1] = ic;
            }
        }
        *id_attno_out = id_attno;
        *inner_mask_out = inner_mask;
        *val_nn_mask_out = val_nn_mask;
        *fact_dim_out = fact_dim;
        Ok(true)
    }
}

pub(super) fn two_level_summary_covered(cand: &CScopePlan) -> Result<bool, SiftError> {
    if cand.spec.summary_oid == 0 || cand.ops.is_null() {
        return Ok(true);
    }
    let pa = crate::plan::host::client::field_pointer(
        cand.ops.cast::<c_void>(),
        crate::plan::host::fields::FD_SIFTSTOREOPS_PREAGG,
    )
    .cast::<sift_pg_base::abi::pg_types::SiftPreaggOps>();
    if pa.is_null() {
        return Ok(true);
    }
    unsafe {
        let mut route: sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute =
            sift_pg_base::zero::FromZeros::new_zeroed();
        let mut dummy_key: u8 = 0;
        route.keys = (&raw mut dummy_key).cast();
        route.summary_oid = cand.spec.summary_oid;
        let mut spec: sift_pg_agg_exec::abi::spec::CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        spec.relid = cand.spec.relid;
        spec.is_table = cand.spec.is_table;
        spec.nparts = -1;
        spec.route = (&raw mut route).cast();
        let f = (*pa).stored_share;
        let share = sift_pg_base::pg::pg_try_call(|| f((&raw const spec).cast()))?;
        Ok(share >= 0.95)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn init_base_scope_plan(
    tc: &TryAuxCtx,
    subroot: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    pairs: *mut sift_abi::PgNode,
    lc_rel: *mut sift_abi::HostRelOptInfo,
    period_rel: *mut sift_abi::PgNode,
    has_union_rows: bool,
    has_lmap: bool,
    inner_folded: u32,
    inner_folded_att: i16,
) -> Result<CScopePlan, SiftError> {
    let mut p: CScopePlan = sift_pg_base::zero::FromZeros::new_zeroed();
    p.scope = tc.scope.cast();
    p.root = subroot;
    p.fact = fact.cast();
    p.pairs = pairs.cast();
    p.lc_rel = lc_rel;
    if !has_union_rows {
        p.period_rel = period_rel.cast();
    }
    p.outer = if has_lmap { false } else { outer_join(subroot)? };
    p.folded = inner_folded;
    p.folded_member_att = inner_folded_att;
    Ok(p)
}

pub(super) unsafe fn open_scope_candidate(
    base: &CScopePlan,
    fact: *mut sift_abi::PgNode,
    ixinfo: *mut sift_abi::PgNode,
) -> Result<Option<(CScopePlan, i32)>, SiftError> {
    unsafe {
        let mut cand: CScopePlan = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_base::guard::copy_opt(base, &mut cand, 1);
        if crate::plan::host::scope::summary::scope_candidate((&raw mut cand).cast(), fact, ixinfo)? == 0 {
            return Ok(None);
        }
        let _ = crate::plan::pb::scope::scope_open_rs((&raw mut cand).cast());
        let nscopes = crate::plan::host::scope::summary::scope_count((&raw mut cand).cast()).unwrap_or(0) as i32;
        Ok(Some((cand, nscopes)))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_two_level_pair(
    tc: &TryAuxCtx,
    subroot: *mut sift_abi::HostPlannerInfo,
    sub_rti: u64,
    lc_rel: *mut sift_abi::HostRelOptInfo,
    period_rel: *mut sift_abi::PgNode,
    union_rows: Option<&[Vec<u64>]>,
    lookup: Option<LookupRels>,
    f_rti: i32,
    p_rti: i32,
    inner_folded: u32,
    inner_folded_att: i16,
) -> Result<bool, SiftError> {
    unsafe {
        let fact = rel_at(subroot.cast(), f_rti)?;
        let pairs = rel_at(subroot.cast(), p_rti)?;
        if fact.is_null() || pairs.is_null() {
            return Ok(false);
        }
        let lc_lat = scope_pg::relation_base(lc_rel.cast())?.2;
        if !bms_is_member(scope_pg::relation_base(fact)?.0 as i32, lc_lat)?
            || !fact_ok(subroot, fact.cast())?
            || scope_pg::relation_shape(pairs)?.2 != 0
        {
            return Ok(false);
        }
        let mut p = init_base_scope_plan(
            tc,
            subroot,
            fact,
            pairs,
            lc_rel,
            period_rel,
            union_rows.is_some(),
            lookup.is_some(),
            inner_folded,
            inner_folded_att,
        )?;
        let joined_ok = if let Some(lk) = lookup {
            pairs_joined_for_lookup(&mut p, lk)?
        } else {
            sift_agg_scope_pairs_joined(&mut p)
        };
        let pok = sift_agg_scope_pairs_ok(&mut p);
        if p.outer || !pok || !joined_ok {
            return Ok(false);
        }

        // Iterate candidate scope indexes on `fact`.
        let ixs = scope_pg::relation_size(fact)?[2];
        for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
            let ixinfo = crate::pg::node_ptr(item);
            let Some((mut cand, nscopes)) = open_scope_candidate(&p, fact, ixinfo)? else {
                continue;
            };
            let mut matched_ok = false;
            for ord in 0..nscopes {
                reset_plan_spec(&mut cand, ord);
                let mut lk_rel_slot =
                    super::two_level_lookup::make_lookup_rel_slot(lookup.map_or(ptr::null_mut(), |lk| lk.entity_rel));
                if lookup.is_some() {
                    cand.lookup_rels = &raw mut lk_rel_slot;
                    cand.nlookup_rels = 1;
                }
                let matches = sift_agg_scope_matches(&mut cand, ord);
                cand.lookup_rels = ptr::null_mut();
                cand.nlookup_rels = 0;
                if !matches {
                    continue;
                }
                let s = cand.scope.cast::<CSiftScopeOpsPrefix>();
                if s.is_null() || (*s).exec.is_null() || cand.summary.is_null() {
                    continue;
                }
                if !plan_pairs_groups_ok(&mut cand).unwrap_or(false) {
                    continue;
                }
                // `member_cover_path` belongs to `subroot` and cannot be attached
                // as a child path of `tc.root`. `has_cover_probe` needs no child path.
                if !cand.member_cover_path.is_null() {
                    continue;
                }
                periods_begin(&mut cand)?;
                let union_period_relid = if union_rows.is_some() && !period_rel.is_null() {
                    scope_pg::relation_base(period_rel)?.0
                } else {
                    0
                };
                let mut union_period_atts = Vec::new();
                let (mut id_attno, mut inner_mask, mut val_nn_mask) = (0i16, 0u8, 0u8);
                let mut cols = Vec::new();
                let mut fact_dim = None;
                if !compile_inner_spec(
                    &mut cand,
                    subroot,
                    lookup,
                    union_period_relid,
                    &mut union_period_atts,
                    &mut id_attno,
                    &mut inner_mask,
                    &mut val_nn_mask,
                    &mut cols,
                    &mut fact_dim,
                )? {
                    continue;
                }
                if !key_filter(&mut cand)? || !compile_fact_quals_rs(&mut cand) || !semi_ok(&mut cand)? {
                    continue;
                }
                if let Some(urows) = union_rows
                    && !compile_union_period_quals(&mut cand, period_rel, urows, &union_period_atts)?
                {
                    continue;
                }
                if cand_has_unsupported_features(&cand) {
                    continue;
                }

                // Compile outer GROUP BY and targetList against `tc.root`.
                let outer_r6 = scope_pg::planner_query(tc.root.cast())?;
                let outer_tl = scope_pg::query_shape(outer_r6.0)?[3];
                let ong = list_len(ptr_addr(outer_r6.2))?;
                let mut outer_mask = 0u8;
                let mut grp_ok = true;
                for gi in 0..ong {
                    let gexpr = cat::sort_expression(list_nth(ptr_addr(outer_r6.2), gi)?, outer_tl)?;
                    match resolve_sub_var(ptr_addr(gexpr), sub_rti, &cols)? {
                        Some(InnerCol::LcStr(sidx)) => {
                            let Some(slot) = lc_assign_group_slot(
                                &mut cand.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR],
                                &mut cand.spec.lc_ngroup_strs,
                                sidx,
                            ) else {
                                grp_ok = false;
                                break;
                            };
                            sift_rs_scope_plan_add_col(&mut cand, gexpr, scope_col_slot(KIND_LC_STR, slot))?;
                            outer_mask |= 1u8 << sidx;
                        }
                        Some(InnerCol::Period(pcol)) => {
                            if cand.spec.nperiods <= 0 {
                                grp_ok = false;
                                break;
                            }
                            sift_rs_scope_plan_add_col(&mut cand, gexpr, pcol)?;
                        }
                        Some(InnerCol::Month) => {
                            cand.spec.by_month = true;
                            sift_rs_scope_plan_add_col(&mut cand, gexpr, SCOPE_COL_MONTH)?;
                        }
                        Some(InnerCol::FactDim(_)) => {
                            if !super::two_level_dim::register_outer_fact_dim_opt(&mut cand, gexpr, fact_dim.as_ref())?
                            {
                                grp_ok = false;
                                break;
                            }
                        }
                        _ => {
                            grp_ok = false;
                            break;
                        }
                    }
                }
                let where_mask = lc_where_str_mask(&cand);
                if !grp_ok || (outer_mask | where_mask) != inner_mask {
                    continue;
                }
                let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(tc.out)?.0)?;
                let mut out_ok = true;
                for ei in 0..list_len(out_exprs)? {
                    if !walk_outer_expr(&mut cand, list_nth(out_exprs, ei)?, sub_rti, &cols, val_nn_mask)? {
                        out_ok = false;
                        break;
                    }
                }
                if !out_ok || cand.spec.naggs == 0 {
                    continue;
                }
                if !two_level_summary_covered(&cand)? {
                    continue;
                }
                emit_two_level_cand(tc, &mut cand, out_exprs, false)?;
                matched_ok = true;
                break;
            }
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
            if matched_ok {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(super) fn try_two_level_list_cube(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    if try_two_level_list_cube_direct(tc)? {
        return Ok(true);
    }
    super::two_level_union::try_two_level_union_list_cube(tc)
}

fn try_two_level_list_cube_direct(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    unsafe {
        let rels = ptr_addr((*tc.semi).rels);
        if bms_count(rels)? != 1 {
            return Ok(false);
        }
        if !query_plain_agg_shape(tc.root)? {
            return Ok(false);
        }
        let sub_rti = sift_pg_base::pg::ast::bms_iter(rels as *const _).next().unwrap_or(-1);
        let sub_rel = rel_at(tc.root.cast(), sub_rti)?;
        if sub_rel.is_null() {
            return Ok(false);
        }
        let sub_rte = rte_fetch(tc.root.cast(), sub_rti as u32)?;
        if (scope_pg::range_entry(sub_rte)?.0 & 0xF) != RTE_KIND_SUBQUERY {
            return Ok(false);
        }
        if list_len(scope_pg::relation_base(sub_rel)?.1)? != 0 {
            return Ok(false);
        }
        let subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(sub_rel)?[3]);
        if subroot.is_null() || !query_plain_agg_shape(subroot)? {
            return Ok(false);
        }
        let sub_parse = scope_pg::planner_query(subroot.cast())?.0;
        if nodes::volatile(sub_parse)? != 0 {
            return Ok(false);
        }
        let raw_inner_base = ptr_addr(scope_pg::planner_query(subroot.cast())?.1);
        let inner_base = strip_oj_relids(subroot, raw_inner_base)?;
        let (inner_folded, inner_folded_att) = resolve_inner_folded(tc, subroot, inner_base)?;
        let inner_rels = bms_del(bms_copy(inner_base)?, inner_folded as i32)?;
        let nrels = bms_count(inner_rels)?;
        if !(3..=6).contains(&nrels) {
            return Ok(false);
        }
        let jlen = scope_pg::join_summary(subroot.cast())?[0] as i32;
        let max_jlen = 1 + i32::from(inner_folded != 0) + i32::from(nrels >= 4) + i32::from(nrels >= 5);
        if jlen > max_jlen {
            return Ok(false);
        }
        let mut lc_rel: *mut sift_abi::PgNode = ptr::null_mut();
        for r in sift_pg_base::pg::ast::bms_iter(inner_rels as *const _) {
            let rel = rel_at(subroot.cast(), r)?;
            if fn_rel_path(subroot, rel.cast(), ptr::null(), nrels >= 5, true, None, None, None, None)? {
                if !lc_rel.is_null() {
                    return Ok(false);
                }
                lc_rel = rel;
            }
        }
        if lc_rel.is_null() {
            return Ok(false);
        }
        let lc_relid = scope_pg::relation_base(lc_rel)?.0 as i32;
        let mut rem = bms_del(bms_copy(inner_rels)?, lc_relid)?;
        let mut lookup: Option<LookupRels> = None;
        if nrels >= 5 {
            let Some(lk) = detect_lookup_rels(subroot, lc_rel, rem)? else {
                return Ok(false);
            };
            if nodes::rel_has_placeholder(subroot.cast(), lc_relid as u64)? != 0 {
                return Ok(false);
            }
            rem = bms_del(rem, lk.lmap_rti)?;
            rem = bms_del(rem, lk.entity_rti)?;
            lookup = Some(lk);
        } else if !fn_rel_isolated(subroot, lc_rel.cast(), inner_rels)? {
            return Ok(false);
        }
        let mut period_rel: *mut sift_abi::PgNode = ptr::null_mut();
        let mut union_rows: Option<Vec<Vec<u64>>> = None;
        if bms_count(rem)? == 3 {
            let Some((pr, ur)) = super::two_level_periods::find_period_rel(subroot, rem)? else {
                return Ok(false);
            };
            period_rel = pr;
            union_rows = ur;
            let pr_id = scope_pg::relation_base(period_rel)?.0 as i32;
            rem = bms_del(rem, pr_id)?;
        }
        if bms_count(rem)? != 2 {
            return Ok(false);
        }
        let mut it = sift_pg_base::pg::ast::bms_iter(rem as *const _);
        let a = it.next().unwrap_or(-1);
        let b = it.next().unwrap_or(-1);
        for swap in 0..2 {
            let (f_rti, p_rti) = if swap != 0 { (b, a) } else { (a, b) };
            if try_two_level_pair(
                tc,
                subroot,
                sub_rti as u64,
                lc_rel.cast(),
                period_rel,
                union_rows.as_deref(),
                lookup,
                f_rti,
                p_rti,
                inner_folded,
                inner_folded_att,
            )? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
