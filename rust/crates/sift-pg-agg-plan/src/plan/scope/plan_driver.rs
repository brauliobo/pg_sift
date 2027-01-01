use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::NodeOpt;
use crate::plan::abi::scope::{
    CScopeDimJoin, CScopeLookupJoin, CScopeLookupRel, CScopeSpec, CSiftScopeOpsPrefix, CSiftScopeSemi, ScopePlan,
    pg_regrow_array,
};
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::cte::exports::sift_cte_join_needs_deferred_fence;
use crate::plan::pb::refuse;
use crate::plan::pb::scope::scope_shape_why_rs;
use crate::plan::rewrites::partition::{partitioned_rel_ok_impl, sift_agg_live_leaves};
use crate::plan::scope::compile;
use crate::plan::scope::keys_cube::counts::key_count_ok;
use crate::plan::scope::keys_cube::list_cube::try_list_cube;
use crate::plan::scope::match_driver::scope_matches;
use crate::plan::scope::matching::pairs::joined_pairs;
use crate::plan::scope::multi_driver::{try_deferred_lookup, try_dim_compose, try_map_each};
use crate::plan::scope::periods::cover::{outer_join, resolve_semi, semi_ok};
use crate::plan::scope::periods::{try_key_rels, try_periods};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, copy_obj, expr_eq, init_aux_scope_plan, lappend, list_nth, pg_alloc_typed, relids, u2p,
};
use crate::plan::scope::plan_path::emit::{add_path_parts, candidate_cost};
use crate::plan::scope::plan_path::path::scope_alike;
use crate::plan::scope::plan_path::{fact_ok, plan_pairs_groups_ok, plan_refuse_derived, plan_upper_precheck};
use core::ffi::{c_char, c_int};
use core::{iter, mem, ptr, slice};
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgGroupPathExtra, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::planning::{Planning, planning};
use sift_pg_sys::pg::{IndexOptInfo, RelOptInfo};
use sift_scope_plan::plan_core::validate_summary_target;
pub unsafe fn sift_rs_scope_plan_add_col(
    plan: &mut ScopePlan<'_>,
    e: NodeOpt<'_>,
    what: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for te in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(plan.scan_tlist.cast()) {
            let te_expr = crate::pg::node_ptr(nodes::target_entry_fields(te as usize as u64)?.0);
            if expr_eq(te_expr, e.as_ptr())? {
                return Ok(());
            }
        }
        let _ = tail::target_list_add((&raw mut plan.scan_tlist).cast(), copy_obj((e.as_ptr()) as usize as u64)?)?;
        {
            pg_regrow_array(&mut plan.spec.col, plan.spec.ncols, &mut plan.cap_cols, 16);
            let idx = plan.spec.ncols as usize;
            opt_slice_mut(plan.spec.col, idx + 1)[idx] = what;
        }
        plan.spec.ncols += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_plan_order_target_plan(
    plan: &mut ScopePlan<'_>,
    target_exprs: PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ncols = plan.spec.ncols.max(0) as usize;
        if ncols == 0 {
            return Ok(());
        }
        let target_iter = sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(target_exprs.as_ptr().cast());
        let mut tmatches = vec![-1i32; target_iter.len()];
        for (tm, e) in tmatches.iter_mut().zip(target_iter) {
            for (i, te) in
                sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(plan.scan_tlist.cast()).take(ncols).enumerate()
            {
                if expr_eq(crate::pg::node_ptr(nodes::target_entry_fields(te as usize as u64)?.0), e)? {
                    *tm = i as i32;
                    break;
                }
            }
        }
        let cols_in: Vec<i32> = opt_slice(plan.spec.col, ncols).to_vec();
        let mut perm = vec![0i32; ncols];
        let mut cols_out = vec![0i32; ncols];
        let n = sift_scope_plan::plan_core::order_like_target_perm(&tmatches, &cols_in, &mut perm, &mut cols_out);
        let mut sorted = 0u64;
        for (i, &pi) in perm.iter().enumerate().take(n) {
            let te = list_nth((plan.scan_tlist) as usize as u64, pi)?;
            let _ = nodes::set_targetentry_resno(PgRef::from_raw(crate::pg::node_ptr(te)), (i + 1) as u64)?;
            sorted = lappend(sorted, te)?;
        }
        opt_slice_mut(plan.spec.col, n).copy_from_slice(&cols_out[..n]);
        plan.scan_tlist = u2p(sorted);
        Ok(())
    }
}
pub fn reset_plan_spec(plan: &mut ScopePlan<'_>, ord: c_int) {
    let key_type = plan.spec.key_type;
    let relid = tail::relation_info(plan.irel.cast()).map_or(0, |r| r[0] as u32);
    let summary_oid =
        if plan.summary.is_null() { 0 } else { tail::relation_info(plan.summary.cast()).map_or(0, |r| r[0] as u32) };
    let mut sp: CScopeSpec = sift_pg_base::zero::FromZeros::new_zeroed();
    sp.relid = relid;
    sp.summary_oid = summary_oid;
    sp.is_table = plan.index.is_none();
    sp.ord = ord;
    sp.key_type = key_type;
    sp.group_dim = -1;
    sp.use_rollup = -1;
    sp.bin_band_meas = -1;
    plan.spec = sp;
    plan.cap_aggs = 0;
    plan.cap_cols = 0;
    plan.cap_groups = 0;
    plan.cap_filters = 0;
    plan.cap_lookup_groups = 0;
    plan.key_expr = None;
    plan.month_expr = None;
    plan.dim_group_expr = ptr::null_mut();
    plan.member_cover_expr = ptr::null_mut();
    plan.bin_band_expr = ptr::null_mut();
    plan.member_cover_path = ptr::null_mut();
    plan.pairs_member_att = 0;
    plan.bin_qual_meas = -1;
    plan.bin_qual_mask = 63;
    if plan.ndim_rels > 0 {
        plan.spec.dim_joins = pg_alloc_typed::<CScopeDimJoin>(plan.ndim_rels as usize, true).unwrap_or(ptr::null_mut());
    }
    if plan.nlookup_rels > 0 {
        plan.spec.lookups =
            pg_alloc_typed::<CScopeLookupJoin>(plan.nlookup_rels as usize, true).unwrap_or(ptr::null_mut());
    }
    plan.dim_null_exprs = ptr::null_mut();
    plan.lookup_null_exprs = ptr::null_mut();
    plan.lo_exprs = ptr::null_mut();
    plan.hi_exprs = ptr::null_mut();
    plan.dim_set_exprs = ptr::null_mut();
    plan.period_exprs = ptr::null_mut();
    plan.map_out_exprs = ptr::null_mut();
    plan.scan_tlist = ptr::null_mut();
    plan.f8_aggs = ptr::null_mut();
    plan.map_has_cuts = false;
    plan.has_map_distinct_id = false;
    plan.has_map_distinct_ent = false;
    plan.has_distinct_agg = false;
}
fn extract_agg_target_vecs(aggs: &[sift_pg_agg_abi::acc::CSiftAggCall]) -> (Vec<u32>, Vec<i32>, Vec<i32>) {
    let (mut kinds, mut fclauses, mut attnos) =
        (Vec::with_capacity(aggs.len()), Vec::with_capacity(aggs.len()), Vec::with_capacity(aggs.len()));
    for a in aggs {
        kinds.push(a.kind);
        fclauses.push(a.fclause);
        attnos.push(a.arg.attno);
    }
    (kinds, fclauses, attnos)
}
pub fn valid_target(plan: &mut ScopePlan<'_>) -> bool {
    let grain = if plan.spec.by_month { plan.spec.month_grain } else { 0 };
    let (kinds, fclauses, attnos) = extract_agg_target_vecs(plan.spec.aggs());
    let mask = validate_summary_target(
        plan.spec.grouped_const,
        plan.spec.key_given,
        plan.spec.key_array,
        plan.spec.by_key,
        plan.spec.nkey_rel_groups,
        plan.spec.by_month,
        grain,
        plan.spec.nperiods,
        plan.spec.ndim_joins,
        plan.spec.by_member,
        plan.layout.has_entity_month,
        plan.layout.has_dsets,
        plan.spec.has_dim_usage,
        plan.spec.member_rollup,
        plan.has_distinct_agg,
        plan.spec.map_each,
        plan.spec.nlookups,
        plan.leaf.is_some(),
        plan.spec.has_member_rel,
        plan.spec.has_cover_probe,
        plan.spec.dim_mask,
        &kinds,
        &fclauses,
        &attnos,
    );
    plan.spec.dim_mask = mask.unwrap_or(plan.spec.dim_mask);
    mask.is_some()
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Summary,
    Facts,
}
impl ScopePlan<'_> {
    pub fn boxed_copy(&self) -> Box<Self> {
        Box::write(Box::new_uninit(), *self)
    }
    /// Takes back the store and index that `base` has, all that a rejected index changes.
    fn bind_as(&mut self, base: &Self) {
        self.ops = base.ops;
        self.index = base.index;
        self.leaf_index = base.leaf_index;
        self.summary_index = base.summary_index;
        self.table_opfamily = base.table_opfamily;
    }
    fn covers_member(&self) -> bool {
        self.spec.has_member_rel || self.spec.has_cover_probe || self.pairs_member_att != 0
    }
}
fn compile_scope(
    plan: &mut ScopePlan<'_>,
    lookups: (c_int, *mut CScopeLookupRel),
    ord: c_int,
    source: Source,
    extra: *mut PgGroupPathExtra,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let reset = |plan: &mut ScopePlan<'_>| {
        (plan.nlookup_rels, plan.lookup_rels) = lookups;
        reset_plan_spec(plan, ord);
    };
    reset(plan);
    if !scope_matches(plan, ord)? || !plan_pairs_groups_ok(plan)? {
        return Ok(false);
    }
    let compiled = match source {
        Source::Summary => plan.has_exec() && compile::compile_target(plan, extra, out)?,
        Source::Facts => {
            plan.summary.is_null() && !plan.covers_member() && {
                reset(plan);
                compile::compile_scan(plan, extra, out)?
            }
        }
    };
    Ok(compiled && semi_ok(plan)?)
}
fn compile_index(
    plan: &mut ScopePlan<'_>,
    like: Option<&ScopePlan<'_>>,
    source: Source,
    extra: *mut PgGroupPathExtra,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let lookups = (plan.nlookup_rels, plan.lookup_rels);
    plan.open()?;
    let mut found = false;
    for ord in 0..plan.scopes()? {
        found = compile_scope(plan, lookups, ord, source, extra, out)?
            && like.map_or(Ok(true), |like| scope_alike(like, plan))?;
        if found {
            break;
        }
    }
    if !found && source == Source::Summary && !plan.summary.is_null() {
        plan_refuse_derived(plan)?;
    }
    plan.close()?;
    Ok(found)
}
/// Completes `plan` with the cheapest of the table and its indexes that answers the query from `source`.
fn compile_relation<'p>(
    plan: &mut ScopePlan<'p>,
    like: Option<&ScopePlan<'_>>,
    source: Source,
    extra: *mut PgGroupPathExtra,
    out: *mut PgNode,
) -> Result<bool, SiftError> {
    plan.summary_index = None;
    plan.index = None;
    plan.leaf_index = None;
    plan.table_opfamily = ptr::null();
    let rel = plan.table();
    let indexes = rel.indexlist().of::<IndexOptInfo>();
    let mut best: Option<(f64, Box<ScopePlan<'p>>)> = None;
    let mut candidate = plan.boxed_copy();
    for index in iter::once(None).chain(indexes.map(Some)) {
        let usable = match index {
            None => candidate.table_usable()?,
            Some(index) => candidate.take_index(rel, index)?,
        };
        if !usable {
            candidate.bind_as(plan);
            continue;
        }
        if compile_index(&mut candidate, like, source, extra, unsafe { PgRef::from_raw(out) })? {
            let cost = candidate_cost(&candidate)?;
            if best.as_ref().is_none_or(|(least, _)| cost < *least) {
                best = Some((cost, mem::replace(&mut candidate, plan.boxed_copy())));
                continue;
            }
        } else if plan.why.is_null() {
            plan.why = candidate.why;
        }
        *candidate = *plan;
    }
    let Some((_, cheapest)) = best else {
        return Ok(false);
    };
    *plan = *cheapest;
    Ok(true)
}
pub fn compile_summary(
    plan: &mut ScopePlan<'_>,
    extra: *mut PgGroupPathExtra,
    out: *mut PgNode,
) -> Result<bool, SiftError> {
    compile_relation(plan, None, Source::Summary, extra, out)
}
fn try_joined_relations(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    Ok(try_periods(tc)?
        || try_dim_compose(tc)?
        || try_key_rels(tc)?
        || try_map_each(tc)?
        || try_list_cube(tc)?
        || try_deferred_lookup(tc)?)
}
fn pair_plan<'p>(
    tc: &TryAuxCtx<'p>,
    fact: c_int,
    pairs: c_int,
) -> Result<Option<(Box<ScopePlan<'p>>, bool)>, SiftError> {
    let Some(mut plan) = init_aux_scope_plan(tc, fact, pairs, outer_join(tc.query.root().as_ptr().cast())?) else {
        return Ok(None);
    };
    let partitioned = partitioned_rel_ok_impl(Some(tc.query.root()), Some(plan.fact))?;
    let ok = (partitioned || fact_ok(tc.query.root().as_ptr().cast(), plan.fact.as_ptr().cast())?)
        && joined_pairs(&mut plan)?;
    Ok(ok.then_some((plan, partitioned)))
}
fn compile_partitions<'p>(
    tc: &TryAuxCtx<'p>,
    plan: &ScopePlan<'p>,
    source: Source,
) -> Result<Vec<ScopePlan<'p>>, SiftError> {
    // SAFETY: the function gives a list of the partitions of the table.
    let leaves: PgListRef<'p, RelOptInfo> =
        unsafe { PgListRef::from_raw(sift_agg_live_leaves(Some(tc.query.root()), Some(plan.fact)).cast()) };
    let count = leaves.len() as c_int;
    let mut parts = Vec::with_capacity(leaves.len());
    for leaf in leaves.iter().flatten() {
        let mut part = plan.boxed_copy();
        part.leaf = Some(leaf);
        if !compile_relation(&mut part, parts.first(), source, tc.extra, tc.out)? || !key_count_ok(&mut part, count)? {
            return Ok(Vec::new());
        }
        parts.push(*part);
    }
    Ok(parts)
}
fn add_first_path(tc: &TryAuxCtx<'_>, plan: &mut ScopePlan<'_>, partitioned: bool) -> Result<bool, SiftError> {
    for source in [Source::Summary, Source::Facts] {
        if partitioned {
            let mut parts = compile_partitions(tc, plan, source)?;
            if !parts.is_empty() {
                add_path_parts(&mut parts, tc.input_rel.as_ptr().cast(), tc.out, tc.extra)?;
                return Ok(true);
            }
        } else if compile_relation(plan, None, source, tc.extra, tc.out)? {
            add_path_parts(slice::from_mut(plan), tc.input_rel.as_ptr().cast(), tc.out, tc.extra)?;
            return Ok(true);
        }
    }
    Ok(false)
}
fn add_upper_paths(
    ops: &'static CSiftScopeOpsPrefix,
    query: Planning<'_>,
    input: PgRef<'_, RelOptInfo>,
    out: NodeOpt<'_>,
    extra: *mut PgGroupPathExtra,
) -> Result<(), SiftError> {
    let (scope, root) = (ptr::from_ref(ops).cast(), query.root().as_ptr().cast::<HostPlannerInfo>());
    let input_rel = input.as_ptr().cast::<HostRelOptInfo>();
    let semi = unsafe { resolve_semi(PgRef::from_raw(scope), PgRef::from_raw(root), PgRef::from_raw(input_rel)) }?;
    let tc = TryAuxCtx { scope: ops, query, input_rel: input, out: out.as_ptr(), extra, semi: &semi };
    let joins = scope_pg::join_summary(root.cast())?[0] as c_int;
    let rels: Vec<c_int> = relids(semi.rels.cast()).collect();
    let &[first, second] = rels.as_slice() else {
        return refuse_shape(&tc, &semi);
    };
    if joins > 1 + c_int::from(semi.folded != 0) {
        return refuse_shape(&tc, &semi);
    }
    let mut why = ptr::null::<c_char>();
    for (fact, pairs) in [(first, second), (second, first)] {
        let Some((mut plan, partitioned)) = pair_plan(&tc, fact, pairs)? else {
            continue;
        };
        if add_first_path(&tc, &mut plan, partitioned)? {
            return Ok(());
        }
        if why.is_null() && !partitioned {
            why = plan.why;
        }
    }
    if !try_joined_relations(&tc)? && !why.is_null() {
        refuse::arm_refused_cstr_rs("scope", AGG_REFUSE_SCOPE, why, false);
    }
    Ok(())
}
fn refuse_shape(tc: &TryAuxCtx<'_>, semi: &CSiftScopeSemi) -> Result<(), SiftError> {
    if !try_joined_relations(tc)? {
        let base = unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(semi.base.cast()) };
        if let Some(why) = scope_shape_why_rs(tc.query.root(), base)? {
            let _ = refuse::arm_refused_rs("scope", AGG_REFUSE_SCOPE, Some(&why), true, 0.0);
        }
    }
    Ok(())
}
/// Adds the paths that answer an aggregate from a scope.
///
/// # Safety
/// Call in the hook for upper paths, with what PostgreSQL gave to it.
pub unsafe fn scope_upper_paths(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    input_rel: *mut HostRelOptInfo,
    output_rel: *mut HostRelOptInfo,
    extra: *mut PgGroupPathExtra,
) -> Result<(), SiftError> {
    let out = output_rel.cast();
    if !plan_upper_precheck(root, input_rel.cast(), out)? || unsafe { sift_cte_join_needs_deferred_fence(root.cast()) }
    {
        return Ok(());
    }
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |query| {
            query
                .given(input_rel.cast())
                .map_or(Ok(()), |input| add_upper_paths(ops, query, input, PgRef::from_raw(out), extra))
        })
    }
}
