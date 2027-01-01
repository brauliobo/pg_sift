use crate::pg::{NodeOpt, PlanRelOpt};
use crate::plan::abi::scope::{CSiftScopeOpsPrefix, ScopePlan};
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::pb::refuse;
use crate::plan::scope::keys_cube::given_keys::{key_bound, key_filter, pairs_col};
use crate::plan::scope::keys_cube::keys::{route_find, route_match_query};
use crate::plan::scope::match_driver::scope_matches;
use crate::plan::scope::matching::pairs::readable_pairs;
use crate::plan::scope::periods::cover::semi_ok;
use crate::plan::scope::pg_leaf::raw;
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{
    fact_attno, plan_int_keys_expr, plan_route_fact_ok, plan_topk_emit, plan_topk_pair_ok, plan_topk_precheck,
    plan_topk_step,
};
use core::ffi::{c_char, c_int};
use core::{iter, ptr};
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planning::{Planning, planning};
use sift_pg_sys::pg::{Expr, IndexOptInfo};
use sift_scope_plan::plan_core::{is_int_oid, topk_refusal_why};
fn compile_topk(plan: &mut ScopePlan<'_>, target: NodeOpt<'_>, limit: c_int, offset: c_int) -> Result<bool, SiftError> {
    plan.open()?;
    let mut found = false;
    for ord in 0..plan.scopes()? {
        reset_plan_spec(plan, ord);
        plan.spec.topk = true;
        plan.fact_tlist = ptr::null_mut();
        if !scope_matches(plan, ord)? || !key_filter(plan)? || !key_bound(plan) {
            continue;
        }
        let mut failed = None;
        for step in 0..6 {
            if !plan_topk_step(plan, target, step)? {
                failed = Some(step);
                break;
            }
        }
        match failed {
            Some(step) if plan.why.is_null() => {
                plan.why = crate::plan::scope::pg_leaf::cstr_to_pg(topk_refusal_why(step))?
            }
            Some(_) => {}
            None => found = semi_ok(plan)?,
        }
        if found {
            break;
        }
    }
    plan.close()?;
    plan.spec.topk = found;
    plan.spec.limit = limit;
    plan.spec.offset = offset;
    plan.spec.ncols = plan.scan_spec.keys.count();
    Ok(found)
}
fn add_topk_paths<'p>(
    ops: &'static CSiftScopeOpsPrefix,
    planning: Planning<'p>,
    input_rel: PlanRelOpt<'_>,
    out: PgRef<'p, sift_pg_sys::pg::RelOptInfo>,
) -> Result<(), SiftError> {
    let query = planning.root();
    let root = query.as_ptr().cast();
    let Some((rtis, base_rels, target, limit, offset)) = plan_topk_precheck(root, crate::pg::opt_abi(input_rel))?
    else {
        return Ok(());
    };
    let mut why = ptr::null::<c_char>();
    let pairs = rtis.iter().flat_map(|fact| rtis.iter().map(move |pairs| (*fact, *pairs)));
    for (fact_rti, pairs_rti) in pairs.filter(|(fact, pairs)| fact != pairs) {
        let (Some(fact), Some(pairs)) = (query.rel(fact_rti as u32), query.rel(pairs_rti as u32)) else {
            continue;
        };
        let mut plan = ScopePlan::new(ops, query, fact);
        plan.pairs = Some(pairs);
        if !plan_topk_pair_ok(&mut plan, base_rels, target, rtis.len() as i32)? {
            continue;
        }
        let indexes = fact.indexlist().of::<IndexOptInfo>();
        for index in iter::once(None).chain(indexes.map(Some)) {
            let usable = match index {
                None => plan.table_usable()?,
                Some(index) => {
                    plan.table_opfamily = ptr::null();
                    plan.take_index(fact, index)?
                }
            };
            if usable
                && compile_topk(&mut plan, unsafe { PgRef::from_raw(target) }, limit, offset)?
                && plan_topk_emit(&mut plan, planning, out, target)?
            {
                return Ok(());
            }
        }
        if why.is_null() {
            why = plan.why;
        }
    }
    if !why.is_null() {
        refuse::arm_refused_cstr_rs("scope", AGG_REFUSE_SCOPE, why, false);
    }
    Ok(())
}
/// Adds the paths that read the first rows of a query from a scope.
///
/// # Safety
/// Call in the hook for upper paths, with what PostgreSQL gave to it.
pub unsafe fn scope_topk_paths(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    input_rel: *mut HostRelOptInfo,
    output_rel: *mut HostRelOptInfo,
) -> Result<(), SiftError> {
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |plan| {
            add_topk_paths(ops, plan, PgRef::from_raw(input_rel), sift_pg_base::pg::planner::live(output_rel)?)
        })
    }
}
/// The scope of `plan` that lists the rows of `fact_att` by `pairs_att`, and the keys that the query gives it.
fn routed_scope(
    plan: &mut ScopePlan<'_>,
    fact_att: i16,
    pairs_att: i16,
) -> Result<Option<(c_int, *mut PgNode)>, SiftError> {
    plan.open()?;
    let mut routed = None;
    for ord in 0..plan.scopes()? {
        reset_plan_spec(plan, ord);
        let direct = scope_matches(plan, ord)?
            && is_int_oid(plan.spec.key_type)
            && fact_attno(plan, plan.layout.member_col)? == fact_att
            && pairs_col(plan, pairs_att) == plan.leg.member
            && key_filter(plan)?
            && plan.spec.key_given
            && plan_int_keys_expr(raw(plan.key_expr))?;
        let keys = if direct {
            plan.key_expr
        } else if plan.pairs_raw.is_some() {
            route_match_query(plan, ord, fact_att, pairs_att)?
        } else {
            None
        };
        if let Some(keys) = keys {
            routed = Some((ord, keys.as_ptr().cast()));
            break;
        }
    }
    plan.close()?;
    Ok(routed)
}
/// The scope, the keys and the summary index, or 0, that list the rows of `fact_att` by the column `pairs_att` of `pairs`.
///
/// # Safety
/// Call in a hook of the planner for `root`, with its relations and an index of `fact`, or null for the table.
pub unsafe fn scope_route_key(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    [fact, pairs]: [*mut HostRelOptInfo; 2],
    index: *mut HostIndexOptInfo,
    [fact_att, pairs_att]: [i16; 2],
    summaries: bool,
) -> Result<Option<(c_int, *mut Expr, u32)>, SiftError> {
    if !plan_route_fact_ok(root, fact.cast())? {
        return Ok(None);
    }
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |query| {
            let Some(fact) = query.given(fact.cast()) else {
                return Ok(None);
            };
            let mut plan = ScopePlan::new(ops, query.root(), fact);
            (plan.pairs, plan.index) = (query.given(pairs.cast()), query.given(index.cast()));
            plan.route = true;
            if !readable_pairs(&mut plan)? {
                return Ok(None);
            }
            let routed = route_find(&mut plan, fact_att, summaries, |plan| routed_scope(plan, fact_att, pairs_att))?;
            Ok(routed.map(|((ord, keys), summary)| (ord, keys.cast(), summary)))
        })
    }
}
