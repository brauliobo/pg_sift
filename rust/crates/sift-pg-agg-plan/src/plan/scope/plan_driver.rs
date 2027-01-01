use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::planner_node;
use crate::pg::{NodeOpt, opt_abi};
use crate::plan::abi::scope::{
    CScopeDimJoin, CScopeLookupJoin, CScopeSpec, CSiftScopeOpsPrefix, CSiftScopeSemi, LookupRelation, ScopeArray,
    ScopePlan,
};
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::cte::exports::sift_cte_join_needs_deferred_fence;
use crate::plan::pb::refuse;
use crate::plan::pb::scope::scope_shape_why_rs;
use crate::plan::rewrites::partition::{live_leaf_list, partitioned_rel_ok_impl};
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
use crate::plan::scope::pg_leaf::GroupExtra;
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, copy_obj, expr_eq, init_aux_scope_plan, lappend, p2u, pg_alloc_typed, u2p,
};
use crate::plan::scope::plan_path::emit::{add_path_parts, candidate_cost};
use crate::plan::scope::plan_path::path::scope_alike;
use crate::plan::scope::plan_path::{fact_ok, plan_pairs_groups_ok, plan_refuse_derived, plan_upper_precheck};
use core::ffi::c_int;
use core::{iter, mem, ptr, slice};
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgGroupPathExtra};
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
        for te in plan.scan_tlist.iter().flatten() {
            let te_expr = opt_abi(te.expr()).as_ptr();
            if expr_eq(te_expr, e.as_ptr())? {
                return Ok(());
            }
        }
        tail::target_list_add(&mut plan.scan_tlist, copy_obj((e.as_ptr()) as usize as u64)?)?;
        {
            plan.spec.col.reserve_one(plan.spec.ncols, &mut plan.cap_cols, 16)?;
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
        let target_iter = target_exprs.iter();
        let mut tmatches = vec![-1i32; target_iter.len()];
        for (tm, e) in tmatches.iter_mut().zip(target_iter) {
            for (i, te) in plan.scan_tlist.iter().take(ncols).enumerate() {
                if expr_eq(opt_abi(te.and_then(|te| te.expr())).as_ptr(), opt_abi(e).as_ptr())? {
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
            let te = plan.scan_tlist.get(pi as usize);
            let _ = nodes::set_targetentry_resno(opt_abi(te), (i + 1) as u64)?;
            sorted = lappend(sorted, p2u(te.as_ptr()))?;
        }
        opt_slice_mut(plan.spec.col, n).copy_from_slice(&cols_out[..n]);
        plan.scan_tlist = PgListRef::from_raw(u2p(sorted));
        Ok(())
    }
}
pub fn reset_plan_spec(plan: &mut ScopePlan<'_>, ord: c_int) -> Result<(), SiftError> {
    use sift_pg_base::pg::RelFields;
    let key_type = plan.spec.key_type;
    let relid = plan.base_relation()?.oid();
    let summary_oid = plan.summary_index.map_or(0, |index| index.indexoid());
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
    plan.member_cover_expr = None;
    plan.bin_band_expr = None;
    plan.member_cover_path = None;
    plan.pairs_member_att = 0;
    plan.bin_qual_meas = -1;
    plan.bin_qual_mask = 63;
    if !plan.dim_rels.is_empty() {
        plan.spec.dim_joins = pg_alloc_typed::<CScopeDimJoin>(plan.dim_rels.len(), true)?;
    }
    if !plan.lookup_rels.is_empty() {
        plan.spec.lookups = pg_alloc_typed::<CScopeLookupJoin>(plan.lookup_rels.len(), true)?;
    }
    plan.dim_null_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.lookup_null_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.lo_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.hi_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.dim_set_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.period_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.map_out_exprs = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.scan_tlist = sift_pg_base::pg::borrow::PgListRef::NIL;
    plan.f8_aggs.clear();
    plan.map_has_cuts = false;
    plan.has_map_distinct_id = false;
    plan.has_map_distinct_ent = false;
    plan.has_distinct_agg = false;
    Ok(())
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
        Box::new(self.clone())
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
fn compile_scope<'p>(
    plan: &mut ScopePlan<'p>,
    lookups: &[LookupRelation<'p>],
    ord: c_int,
    source: Source,
    extra: GroupExtra<'_>,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let reset = |plan: &mut ScopePlan<'p>| {
        plan.lookup_rels.clear();
        plan.lookup_rels.extend_from_slice(lookups);
        reset_plan_spec(plan, ord)
    };
    reset(plan)?;
    if !scope_matches(plan, ord)? || !plan_pairs_groups_ok(plan)? {
        return Ok(false);
    }
    let compiled = match source {
        Source::Summary => plan.has_exec() && compile::compile_target(plan, extra, out)?,
        Source::Facts => {
            plan.summary_index.is_none() && !plan.covers_member() && {
                reset(plan)?;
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
    extra: GroupExtra<'_>,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let lookups = mem::take(&mut plan.lookup_rels);
    plan.open()?;
    let mut found = false;
    for ord in 0..plan.scopes()? {
        found = compile_scope(plan, &lookups, ord, source, extra, out)?
            && like.map_or(Ok(true), |like| scope_alike(like, plan))?;
        if found {
            break;
        }
    }
    if !found && source == Source::Summary && plan.summary_index.is_some() {
        plan_refuse_derived(plan)?;
    }
    plan.opened = None;
    Ok(found)
}
/// Completes `plan` with the cheapest of the table and its indexes that answers the query from `source`.
fn compile_relation<'p>(
    plan: &mut ScopePlan<'p>,
    like: Option<&ScopePlan<'_>>,
    source: Source,
    extra: GroupExtra<'_>,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    plan.summary_index = None;
    plan.index = None;
    plan.leaf_index = None;
    plan.table_opfamily = &[];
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
        if compile_index(&mut candidate, like, source, extra, out)? {
            let cost = candidate_cost(&candidate)?;
            if best.as_ref().is_none_or(|(least, _)| cost < *least) {
                best = Some((cost, mem::replace(&mut candidate, plan.boxed_copy())));
                continue;
            }
        } else if plan.why.is_none() {
            plan.why = candidate.why.take();
        }
        candidate.as_mut().clone_from(plan);
    }
    let Some((_, cheapest)) = best else {
        return Ok(false);
    };
    *plan = *cheapest;
    Ok(true)
}
pub fn compile_summary(plan: &mut ScopePlan<'_>, extra: GroupExtra<'_>, out: NodeOpt<'_>) -> Result<bool, SiftError> {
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
    let Some(mut plan) = init_aux_scope_plan(tc, fact, pairs, outer_join(tc.query.root())) else {
        return Ok(None);
    };
    let partitioned = partitioned_rel_ok_impl(Some(tc.query.root()), Some(plan.fact))?;
    let ok = (partitioned || fact_ok(plan.root, plan.fact)) && joined_pairs(&mut plan)?;
    Ok(ok.then_some((plan, partitioned)))
}
fn compile_partitions<'p>(
    tc: &TryAuxCtx<'p>,
    plan: &ScopePlan<'p>,
    source: Source,
) -> Result<Vec<ScopePlan<'p>>, SiftError> {
    let leaves: PgListRef<'p, RelOptInfo> = live_leaf_list(tc.query.root(), plan.fact)?;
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
                add_path_parts(&mut parts, tc.input_rel, tc.out, tc.extra)?;
                return Ok(true);
            }
        } else if compile_relation(plan, None, source, tc.extra, tc.out)? {
            add_path_parts(slice::from_mut(plan), tc.input_rel, tc.out, tc.extra)?;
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
    extra: GroupExtra<'_>,
) -> Result<(), SiftError> {
    let (scope, root) = (ptr::from_ref(ops).cast(), query.root().as_ptr().cast::<HostPlannerInfo>());
    let input_rel = input.as_ptr().cast::<HostRelOptInfo>();
    let semi = unsafe { resolve_semi(PgRef::from_raw(scope), PgRef::from_raw(root), PgRef::from_raw(input_rel)) }?;
    let tc = TryAuxCtx { scope: ops, query, input_rel: input, out, extra, semi: &semi };
    let joins = scope_pg::join_summary(planner_node(&root.cast()))[0] as c_int;
    let rels: Vec<c_int> = tc.relations().iter().map(|r| r as i32).collect();
    let &[first, second] = rels.as_slice() else {
        return refuse_shape(&tc, &semi);
    };
    if joins > 1 + c_int::from(semi.folded != 0) {
        return refuse_shape(&tc, &semi);
    }
    let mut why = None;
    for (fact, pairs) in [(first, second), (second, first)] {
        let Some((mut plan, partitioned)) = pair_plan(&tc, fact, pairs)? else {
            continue;
        };
        if add_first_path(&tc, &mut plan, partitioned)? {
            return Ok(());
        }
        if why.is_none() && !partitioned {
            why = plan.why.take();
        }
    }
    if !try_joined_relations(&tc)? && why.is_some() {
        refuse::arm_refused_rs("scope", AGG_REFUSE_SCOPE, why.as_deref(), false, 0.0)?;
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
    if !plan_upper_precheck(planner_node(&root.cast()), planner_node(&input_rel.cast()), planner_node(&out))?
        || unsafe { sift_cte_join_needs_deferred_fence(root.cast()) }
    {
        return Ok(());
    }
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |query| {
            query.given(input_rel.cast()).map_or(Ok(()), |input| {
                add_upper_paths(ops, query, input, PgRef::from_raw(out), PgRef::from_raw(extra))
            })
        })
    }
}
