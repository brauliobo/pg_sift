use super::list_cube::{add_filter, add_predicate, aggregate_of, bind_lists, number_column, text_column};
use super::two_level_lookup::{
    LookupRels, detect_lookup_rels, mapped_text_column, not_null_texts, pairs_joined_for_lookup,
    verify_lookup_entity_join,
};
use super::two_level_outer::walk_outer_expr;
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::abi::scope::{CScopeListCubeFilter, SCOPE_LAYOUT_LC_STR, ScopePlan};
use crate::plan::pb::sys_ref;
use crate::plan::scope::compile::{KIND_LC_STR, compile_fact_quals, scope_col_slot};
use crate::plan::scope::keys_cube::given_keys::key_filter;
use crate::plan::scope::lookup_map::document::{document_rel, has_placeholder, is_isolated};
use crate::plan::scope::match_driver::scope_matches;
use crate::plan::scope::matching::pairs::{join_pairs, readable_pairs};
use crate::plan::scope::periods::cover::{folded_rel, outer_join, semi_ok, table_col_is_unique};
use crate::plan::scope::periods::{Periods, find_period_rel};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, bms_members, list_len, list_nth, strip_relabel,
};
use crate::plan::scope::plan_driver::{
    reset_plan_spec, sift_rs_scope_plan_add_col, sift_rs_scope_plan_order_target_plan,
};
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col, plan_pairs_groups_ok};
use core::{ptr, slice};
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT};
use sift_abi::{HostPlannerInfo, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::exprs;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{Aggref, IndexOptInfo, NullTest, NullTestType, PlannerInfo, RelOptInfo, RestrictInfo, Var};
use sift_scope_plan::spec::SCOPE_COL_MONTH;
use sift_vec::scope_plan::cube_dim_engine::lc_assign_group_slot;

type Expr<'a> = PgRef<'a, Node>;

pub(super) const ST_VAR: u64 = 1;
pub(super) const ST_OPEXPR: u64 = 3;
pub(super) const ST_AGGREF: u64 = 21;
pub(super) const RTE_KIND_SUBQUERY: u64 = 2;
pub(super) const AP_RTE_CTE: u64 = 3;
pub(super) const AP_RTE_RELATION: u64 = 5;

use sift_f2_agg::scope::exec::SLC_FLT_IS_NOT_NULL;
pub(super) use sift_f2_agg::scope::exec::{SLC_FLT_ROLLUP_ARM, SLC_FLT_VAL_NOT_NULL};
pub(super) use sift_vec::scope_plan::ST_BOOLEXPR;
pub(in crate::plan::scope) const QUERY_HAS_SET_RETURNING: u64 = 1 << 2;
const QUERY_HAS_SUBLINKS: u64 = 1 << 5;
pub(crate) const KIND_PERIOD: i32 = 4;

pub(super) use crate::pg::u64_ptr as addr_ptr;

#[inline]
pub(super) fn ptr_addr<T>(p: *const T) -> u64 {
    p.addr() as u64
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

pub(super) fn query_plain_agg_shape(root: Option<PgRef<'_, sift_pg_sys::pg::PlannerInfo>>) -> Result<bool, SiftError> {
    let r = scope_pg::planner_query(root);
    if r.0.is_none() {
        return Ok(false);
    }
    let feat = scope_pg::query_features(r.0);
    let clauses = scope_pg::query_clauses(r.0);
    let lim = scope_pg::query_limits(r.0);
    // Disallow window funcs (bit 1), SRFs (bit 2), RLS (bit 3), distinctOn (bit 4),
    // modifying CTE (bit 6), groupingSets, distinctClause, setOperations, havingQual,
    // limit/offset, rowMarks.
    if (feat.0 & ((1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6))) != 0
        || feat.2 != 0
        || feat.3 != 0
        || !clauses.0.is_none()
        || !clauses.2.is_none()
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

/// The filter that `predicate` is, added to the plan. Of the numbers it can only test for NULL, in a `WHERE` clause.
pub(super) fn add_list_predicate(
    plan: &mut ScopePlan<'_>,
    predicate: Option<Expr<'_>>,
    is_where: bool,
) -> Result<Option<i32>, SiftError> {
    let test = predicate.filter(|_| is_where).and_then(exprs::unrelabeled).and_then(PgRef::cast::<NullTest>);
    let test = test.filter(|test| test.nulltesttype() == NullTestType::IS_NOT_NULL && !test.argisrow());
    match test.and_then(|test| number_column(plan, test.arg())) {
        Some(column) => {
            let op = SLC_FLT_VAL_NOT_NULL;
            Ok(add_filter(plan, CScopeListCubeFilter { str_idx: column as u8, op, is_where: 1, val_idx: -1 }))
        }
        None => add_predicate(plan, predicate, is_where),
    }
}

pub(in crate::plan::scope) fn query_plain_select_shape(parse: scope_pg::Query<'_>, reject_sublinks: bool) -> bool {
    selects_only(parse, if reject_sublinks { 0 } else { QUERY_HAS_SUBLINKS })
}

/// `parse` only selects from its relations and has at most the features `allowed`.
pub(in crate::plan::scope) fn selects_only(parse: scope_pg::Query<'_>, allowed: u64) -> bool {
    if parse.is_none() {
        return false;
    }
    let feat = scope_pg::query_features(parse);
    let clauses = scope_pg::query_clauses(parse);
    let lim = scope_pg::query_limits(parse);
    (feat.0 & 0x7f & !allowed) == 0
        && feat.1 == 0
        && feat.2 == 0
        && feat.3 == 0
        && clauses.0.is_none()
        && clauses.1.is_empty()
        && clauses.2.is_none()
        && lim.0 == 0
        && lim.1 == 0
        && lim.3 == 0
}

pub(super) fn strip_oj_relids(root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>, raw: u64) -> Result<u64, SiftError> {
    let mut out = bms_copy(raw)?;
    for r in unsafe { sift_pg_base::pg::ast::bms_iter(raw as *const _) } {
        if root.rel(r as u32).is_none() {
            out = bms_del(out, r)?;
        }
    }
    Ok(out)
}

pub(super) fn cand_has_unsupported_features(cand: &ScopePlan<'_>) -> bool {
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

/// What an aggregate of the inner query gives; `value_mask` has the numbers that a filter holds to be not NULL.
pub(super) fn classify_inner_aggregate(
    plan: &mut ScopePlan<'_>,
    call: PgRef<'_, Aggref>,
    id: Option<i16>,
    value_mask: u8,
) -> Result<Option<InnerCol>, SiftError> {
    if !call.aggdistinct().is_empty() || !call.aggorder().is_empty() {
        return Ok(None);
    }
    let mut fclause = 0;
    if call.aggfilter().is_some() {
        let Some(filter) = add_list_predicate(plan, call.aggfilter(), false)? else { return Ok(None) };
        fclause = 1 + filter;
    }
    if call.aggstar() {
        return Ok(Some(InnerCol::ElemCount { fclause }));
    }
    let Some((kind, argument)) = aggregate_of(call)? else { return Ok(None) };
    let number = number_column(plan, argument);
    let is_id = || {
        argument.and_then(exprs::unrelabeled).and_then(PgRef::cast::<Var>).is_some_and(|column| {
            column.varno() as u32 == plan.fact.relid() && column.varlevelsup() == 0 && Some(column.varattno()) == id
        })
    };
    Ok(match kind {
        SAGG_AVG if fclause == 0 => number.map(|column| InnerCol::FactAvg(column as u8)),
        SAGG_COUNT if is_id() || number.is_some_and(|column| value_mask & (1 << column) != 0) => {
            Some(InnerCol::ElemCount { fclause })
        }
        _ => None,
    })
}

/// Which list columns the clauses on the lists hold to be not NULL, one bit for each.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NotNullColumns {
    pub(super) numbers: u8,
    pub(super) texts: u8,
}

/// Adds the clauses on the lists as filters; `None` when one is no filter.
pub(super) fn add_list_clauses(plan: &mut ScopePlan<'_>) -> Result<Option<NotNullColumns>, SiftError> {
    let Some(lists) = plan.lc_rel else { return Ok(None) };
    let mut found = NotNullColumns::default();
    for clause in lists.baserestrictinfo().of::<RestrictInfo>() {
        if clause.pseudoconstant() {
            return Ok(None);
        }
        let Some(filter) = add_list_predicate(plan, clause.clause(), true)? else { return Ok(None) };
        let filter = plan.spec.lc_filters[filter as usize];
        match filter.op {
            SLC_FLT_VAL_NOT_NULL => found.numbers |= 1 << filter.str_idx,
            SLC_FLT_IS_NOT_NULL if filter.str_idx < 3 => found.texts |= 1 << filter.str_idx,
            _ => {}
        }
    }
    Ok(Some(found))
}

pub(super) fn match_fact_id_or_member_var(
    cand: &ScopePlan<'_>,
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
    if index_col(cand, crate::pg::planner_node(&crate::pg::node_ptr(bare)))? == cand.layout.member_col
        || att == fact_attno(cand, cand.layout.member_col)?
    {
        return Ok(true);
    }
    if table_col_is_unique(fact_relid, att)? {
        *id_attno = att;
        *id_notnull = bms_is_member(i32::from(att), fnn)?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn lc_where_str_mask(cand: &ScopePlan<'_>) -> u8 {
    let mut where_mask = 0u8;
    for f in 0..usize::from(cand.spec.lc_nfilters) {
        let flt = cand.spec.lc_filters[f];
        if flt.is_where != 0 && flt.op != SLC_FLT_VAL_NOT_NULL && flt.op != SLC_FLT_ROLLUP_ARM && flt.str_idx < 3 {
            where_mask |= 1u8 << flt.str_idx;
        }
    }
    where_mask
}

pub(super) fn emit_two_level_cand<'p>(
    tc: &TryAuxCtx<'p>,
    cand: &mut ScopePlan<'p>,
    out_exprs: u64,
) -> Result<(), SiftError> {
    unsafe {
        cand.root = tc.query.root();
        sift_rs_scope_plan_order_target_plan(cand, PgListRef::from_raw(addr_ptr(out_exprs)))?;
        add_path_parts(slice::from_mut(cand), tc.input_rel, tc.out, tc.extra)?;
        Ok(())
    }
}

unsafe fn compile_inner_spec<'a>(
    pl: &mut ScopePlan<'a>,
    subroot: PlanRootOpt<'_>,
    lookup: Option<LookupRels>,
    periods: &mut Periods<'a>,
    id_attno_out: &mut i16,
    inner_mask_out: &mut u8,
    val_nn_mask_out: &mut u8,
    cols_out: &mut Vec<InnerCol>,
    fact_dim_out: &mut Option<super::two_level_dim::FactDimMatch>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(matched) = bind_lists(pl, lookup.is_some(), true)? else {
            return Ok(false);
        };
        let fid = scope_pg::relation_base(Some(pl.fact)).0;
        if let Some(lk) = lookup
            && (!verify_lookup_entity_join(subroot, fid as i32, lk)?
                || !PgRef::from_raw(lk.lmap_rel.cast()).is_some_and(|rel| not_null_texts(pl, rel) & 1 != 0))
        {
            return Ok(false);
        }
        let Some(NotNullColumns { numbers: val_nn_mask, .. }) = add_list_clauses(pl)? else { return Ok(false) };
        pl.spec.list_cube = true;
        pl.spec.lc_group_idx = matched as u8;

        // Inspect inner GROUP BY: require unique fact ID + optional member_id + lc string cols.
        let r6 = scope_pg::planner_query(crate::plan::pb::sys_ref(subroot));
        let tlist = scope_pg::query_shape(r6.0)[3];
        let ng = list_len(ptr_addr(r6.2.as_ptr().cast::<sift_abi::PgNode>()))?;
        if ng == 0 {
            return Ok(false);
        }
        let fact_relid = sys_ref(subroot).and_then(|root| root.rte(fid as u32)).map_or(0, |rte| rte.relid());
        let fnn = scope_pg::relation_paths(Some(pl.fact)).2;
        let mut id_attno = 0i16;
        let mut id_notnull = false;
        let mut inner_mask = 0u8;
        let mut fact_dim: Option<super::two_level_dim::FactDimMatch> = None;
        for i in 0..ng {
            let expr = cat::sort_expression(list_nth(ptr_addr(r6.2.as_ptr().cast::<sift_abi::PgNode>()), i)?, tlist)?;
            if let Some(lk) = lookup {
                if let Some(sidx) = mapped_text_column(pl, PgRef::from_raw(expr.cast()), lk.lmap_rti as u32) {
                    inner_mask |= 1u8 << sidx;
                    continue;
                }
            } else if let Some(sidx) = text_column(pl, PgRef::from_raw(expr.cast())) {
                inner_mask |= 1u8 << (sidx as u8);
                continue;
            }
            let node = PgRef::from_raw(expr.cast());
            if (pl.period_rel.is_some() && periods.label(pl, node)?.is_some()) || periods.time_group(pl, node)? {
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
                if let Some(sidx) = mapped_text_column(pl, PgRef::from_raw(addr_ptr(e)), lk.lmap_rti as u32) {
                    cols_out[resno - 1] = InnerCol::LcStr(sidx);
                    continue;
                }
            } else if let Some(sidx) = text_column(pl, PgRef::from_raw(addr_ptr(e))) {
                cols_out[resno - 1] = InnerCol::LcStr(sidx as u8);
                continue;
            }
            if pl.period_rel.is_some()
                && let Some(pcol) = periods.label(pl, PgRef::from_raw(addr_ptr(e)))?
            {
                cols_out[resno - 1] = InnerCol::Period(pcol);
                continue;
            }
            if periods.time_group(pl, PgRef::from_raw(addr_ptr(e)))? {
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
                    } else if index_col(pl, crate::pg::planner_node(&crate::pg::node_ptr(bare)))?
                        == pl.layout.member_col
                        || att == fact_attno(pl, pl.layout.member_col)?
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
                && let Some(call) = PgRef::from_raw(addr_ptr(bare))
                && let Some(ic) = classify_inner_aggregate(pl, call, id_notnull.then_some(id_attno), val_nn_mask)?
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

pub(super) fn two_level_summary_covered(cand: &ScopePlan<'_>) -> Result<bool, SiftError> {
    let Some(ops) = cand.ops.filter(|_| cand.spec.summary_oid != 0) else { return Ok(true) };
    let pa = ops.preagg.cast_mut().cast::<sift_pg_base::abi::pg_types::SiftPreaggOps>();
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
        spec.summary_alone = true;
        spec.route = (&raw mut route).cast();
        let f = (*pa).stored_share;
        let share = sift_pg_base::pg::pg_try_call(|| f((&raw const spec).cast()))?;
        Ok(share >= 0.95)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn init_base_scope_plan<'p>(
    tc: &TryAuxCtx<'p>,
    subroot: *mut HostPlannerInfo,
    fact: *mut PgNode,
    pairs: *mut PgNode,
    lc_rel: *mut sift_abi::HostRelOptInfo,
    period_rel: *mut PgNode,
    has_lmap: bool,
    inner_folded: u32,
    inner_folded_att: i16,
) -> Result<Box<ScopePlan<'p>>, SiftError> {
    // SAFETY: the caller passes relations of `subroot`, which live as long as the query of `tc`.
    let (root, rels) = unsafe {
        let rels = [fact, pairs, lc_rel.cast(), period_rel].map(|rel| tc.query.given::<RelOptInfo>(rel.cast()));
        (tc.query.given(subroot.cast()), rels)
    };
    let ([Some(fact), pairs, lc_rel, period_rel], Some(root)) = (rels, root) else {
        return Err(SiftError::invariant("a scope plan has no table"));
    };
    let mut p = Box::new(ScopePlan::new(tc.scope, root, fact));
    p.pairs = pairs;
    p.lc_rel = lc_rel;
    p.period_rel = period_rel;
    p.outer = !has_lmap && outer_join(root);
    p.folded = inner_folded;
    p.folded_member_att = inner_folded_att;
    Ok(p)
}

pub(super) fn open_scope_candidate<'p>(
    base: &ScopePlan<'p>,
    index: PgRef<'p, IndexOptInfo>,
) -> Result<Option<(Box<ScopePlan<'p>>, i32)>, SiftError> {
    let mut cand = base.boxed_copy();
    if !cand.take_index(base.fact, index)? {
        return Ok(None);
    }
    cand.open()?;
    let nscopes = cand.scopes()?;
    Ok(Some((cand, nscopes)))
}

#[allow(clippy::too_many_arguments)]
unsafe fn try_two_level_pair<'p>(
    tc: &TryAuxCtx<'p>,
    subroot: PlanRootOpt<'_>,
    sub_rti: u64,
    lc_rel: PlanRelOpt<'_>,
    period_rel: NodeOpt<'_>,
    lookup: Option<LookupRels>,
    f_rti: i32,
    p_rti: i32,
    inner_folded: u32,
    inner_folded_att: i16,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(root) = sys_ref(subroot) else { return Ok(false) };
        let Some(fact) = root.rel(f_rti as u32) else { return Ok(false) };
        let pairs = opt_abi(sys_ref(subroot).and_then(|root| root.rel(p_rti as u32))).as_ptr();
        if pairs.is_null() {
            return Ok(false);
        }
        let lc_lat = scope_pg::relation_base(crate::plan::pb::sys_ref(lc_rel)).2;
        if !bms_is_member(fact.relid() as i32, lc_lat)?
            || !fact_ok(root, fact)
            || scope_pg::relation_shape(planner_node(&pairs)).2 != 0
        {
            return Ok(false);
        }
        let mut p = init_base_scope_plan(
            tc,
            subroot.as_ptr(),
            fact.as_ptr().cast(),
            pairs,
            lc_rel.as_ptr(),
            period_rel.as_ptr(),
            lookup.is_some(),
            inner_folded,
            inner_folded_att,
        )?;
        let joined_ok = if let Some(lk) = lookup {
            pairs_joined_for_lookup(&mut p, lk)?
        } else {
            join_pairs(&mut p)?;
            true
        };
        let pok = readable_pairs(&mut p)?;
        if p.outer || !pok || !joined_ok {
            return Ok(false);
        }

        // Iterate candidate scope indexes on `fact`.
        for index in p.fact.indexlist().of::<IndexOptInfo>() {
            let Some((mut cand, nscopes)) = open_scope_candidate(&p, index)? else {
                continue;
            };
            let mut matched_ok = false;
            for ord in 0..nscopes {
                reset_plan_spec(&mut cand, ord)?;
                if let Some(lk) = lookup {
                    cand.lookup_rels.push(crate::plan::abi::scope::LookupRelation::new(
                        sift_pg_base::pg::planner::live(lk.entity_rel)?,
                        false,
                    ));
                }
                let matches = scope_matches(&mut cand, ord)?;
                cand.lookup_rels.clear();
                if !matches {
                    continue;
                }
                if !cand.has_exec() || cand.summary_index.is_none() {
                    continue;
                }
                if !plan_pairs_groups_ok(&mut cand)? {
                    continue;
                }
                // `member_cover_path` belongs to `subroot` and cannot be attached
                // as a child path of `tc.query.root()`. `has_cover_probe` needs no child path.
                if cand.member_cover_path.is_some() {
                    continue;
                }
                let mut periods = Periods::with_arms(&cand)?;
                let (mut id_attno, mut inner_mask, mut val_nn_mask) = (0i16, 0u8, 0u8);
                let mut cols = Vec::new();
                let mut fact_dim = None;
                if !compile_inner_spec(
                    &mut cand,
                    subroot,
                    lookup,
                    &mut periods,
                    &mut id_attno,
                    &mut inner_mask,
                    &mut val_nn_mask,
                    &mut cols,
                    &mut fact_dim,
                )? {
                    continue;
                }
                if !key_filter(&mut cand)? || !compile_fact_quals(&mut cand, periods)? || !semi_ok(&mut cand)? {
                    continue;
                }
                if cand_has_unsupported_features(&cand) {
                    continue;
                }

                // Compile outer GROUP BY and targetList against `tc.query.root()`.
                let outer_r6 = scope_pg::planner_query(Some(tc.query.root()));
                let outer_tl = scope_pg::query_shape(outer_r6.0)[3];
                let ong = list_len(ptr_addr(outer_r6.2.as_ptr().cast::<sift_abi::PgNode>()))?;
                let mut outer_mask = 0u8;
                let mut grp_ok = true;
                for gi in 0..ong {
                    let gexpr = cat::sort_expression(
                        list_nth(ptr_addr(outer_r6.2.as_ptr().cast::<sift_abi::PgNode>()), gi)?,
                        outer_tl,
                    )?;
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
                            sift_rs_scope_plan_add_col(
                                &mut cand,
                                PgRef::from_raw(gexpr),
                                scope_col_slot(KIND_LC_STR, slot),
                            )?;
                            outer_mask |= 1u8 << sidx;
                        }
                        Some(InnerCol::Period(pcol)) => {
                            if cand.spec.nperiods <= 0 {
                                grp_ok = false;
                                break;
                            }
                            sift_rs_scope_plan_add_col(&mut cand, PgRef::from_raw(gexpr), pcol)?;
                        }
                        Some(InnerCol::Month) => {
                            cand.spec.by_month = true;
                            sift_rs_scope_plan_add_col(&mut cand, PgRef::from_raw(gexpr), SCOPE_COL_MONTH)?;
                        }
                        Some(InnerCol::FactDim(_)) => {
                            if !super::two_level_dim::register_outer_fact_dim_opt(
                                &mut cand,
                                PgRef::from_raw(gexpr),
                                fact_dim.as_ref(),
                            )? {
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
                let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(crate::plan::pb::typed(tc.out)).0)?;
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
                emit_two_level_cand(tc, &mut cand, out_exprs)?;
                matched_ok = true;
                break;
            }
            if matched_ok {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(super) fn try_two_level_list_cube(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    if try_two_level_list_cube_direct(tc)? {
        return Ok(true);
    }
    super::two_level_union::try_two_level_union_list_cube(tc)
}

fn try_two_level_list_cube_direct(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    unsafe {
        let rels = ptr_addr((*tc.semi).rels);
        if bms_count(rels)? != 1 {
            return Ok(false);
        }
        if !query_plain_agg_shape(Some(tc.query.root()))? {
            return Ok(false);
        }
        let sub_rti = sift_pg_base::pg::ast::bms_iter(rels as *const _).next().unwrap_or(-1);
        let Some(sub_rel) = tc.query.root().rel(sub_rti as u32) else { return Ok(false) };
        let Some(sub_rte) = tc.query.root().rte(sub_rti as u32) else { return Ok(false) };
        if sub_rte.rtekind() != sift_pg_sys::pg::RTEKind::RTE_SUBQUERY || !sub_rel.baserestrictinfo().is_empty() {
            return Ok(false);
        }
        let Some(inner) = sub_rel.subroot() else { return Ok(false) };
        let subroot = inner.as_ptr().cast::<HostPlannerInfo>();
        if !query_plain_agg_shape(planner_node(&subroot.cast()))? {
            return Ok(false);
        }
        let sub_parse = scope_pg::planner_query(planner_node(&subroot.cast())).0.as_ptr().cast::<sift_abi::PgNode>();
        if nodes::volatile(sub_parse)? != 0 {
            return Ok(false);
        }
        let raw_inner_base =
            ptr_addr(scope_pg::planner_query(planner_node(&subroot.cast())).1.as_ptr().cast::<sift_abi::PgNode>());
        let inner_base = strip_oj_relids(inner, raw_inner_base)?;
        let (inner_folded, inner_folded_att) =
            folded_rel(PgRef::from_raw(ptr::from_ref(tc.scope).cast()), PgRef::from_raw(subroot), inner_base)?;
        let inner_rels = bms_del(bms_copy(inner_base)?, inner_folded as i32)?;
        let nrels = bms_count(inner_rels)?;
        if !(3..=6).contains(&nrels) {
            return Ok(false);
        }
        let jlen = scope_pg::join_summary(planner_node(&subroot.cast()))[0] as i32;
        let max_jlen = 1 + i32::from(inner_folded != 0) + i32::from(nrels >= 4) + i32::from(nrels >= 5);
        if jlen > max_jlen {
            return Ok(false);
        }
        let Some(query) = tc.query.given::<PlannerInfo>(subroot.cast()) else { return Ok(false) };
        let mut lc_rel: *mut PgNode = ptr::null_mut();
        for r in sift_pg_base::pg::ast::bms_iter(inner_rels as *const _) {
            let Some(rel) = query.rel(r as u32) else { continue };
            if document_rel(query, rel, nrels >= 5, true)?.is_some() {
                if !lc_rel.is_null() {
                    return Ok(false);
                }
                lc_rel = rel.as_ptr().cast();
            }
        }
        if lc_rel.is_null() {
            return Ok(false);
        }
        let lc_relid = scope_pg::relation_base(planner_node(&lc_rel)).0 as i32;
        let mut rem = bms_del(bms_copy(inner_rels)?, lc_relid)?;
        let mut lookup: Option<LookupRels> = None;
        if nrels >= 5 {
            let Some(lk) = detect_lookup_rels(PgRef::from_raw(subroot), PgRef::from_raw(lc_rel), rem)? else {
                return Ok(false);
            };
            if has_placeholder(query, lc_relid as u32) {
                return Ok(false);
            }
            rem = bms_del(rem, lk.lmap_rti)?;
            rem = bms_del(rem, lk.entity_rti)?;
            lookup = Some(lk);
        } else if let Some(lists) = PgRef::from_raw(lc_rel.cast())
            && !is_isolated(query, lists, PgSet::from_raw(addr_ptr(inner_rels)))?
        {
            return Ok(false);
        }
        let mut period_rel: *mut PgNode = ptr::null_mut();
        if bms_count(rem)? == 3 {
            let Some((pr, _)) = find_period_rel(PgRef::from_raw(subroot), bms_members(rem))? else {
                return Ok(false);
            };
            period_rel = pr;
            let pr_id = scope_pg::relation_base(planner_node(&period_rel)).0 as i32;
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
                PgRef::from_raw(subroot),
                sub_rti as u64,
                PgRef::from_raw(lc_rel.cast()),
                PgRef::from_raw(period_rel),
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
