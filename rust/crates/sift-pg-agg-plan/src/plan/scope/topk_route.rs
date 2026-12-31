use crate::plan::abi::scope::{CSiftScopeOpsPrefix, ScopePlan};
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::pb::refuse;
use crate::plan::scope::keys_cube::keys::{key_bound, key_filter, pairs_col, route_find, route_match_query};
use crate::plan::scope::match_driver::scope_matches;
use crate::plan::scope::matching::pairs::readable_pairs;
use crate::plan::scope::periods::cover::semi_ok;
use crate::plan::scope::pg_leaf::scope_pg_call;
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{
    fact_attno, plan_int_keys_expr, plan_route_fact_ok, plan_topk_emit, plan_topk_pair_ok, plan_topk_precheck,
    plan_topk_step,
};
use crate::plan::scope::refusals::sift_rs_scope_plan_topk_why;
use core::ffi::{c_char, c_int};
use core::{iter, ptr};
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{IndexOptInfo, PlannerInfo};
use sift_scope_plan::plan_core::is_int_oid;
fn compile_topk(plan: &mut ScopePlan<'_>, target: *mut PgNode, limit: c_int, offset: c_int) -> Result<bool, SiftError> {
    plan.open()?;
    let mut found = false;
    for ord in 0..plan.scopes()? {
        reset_plan_spec(plan, ord);
        plan.spec.topk = true;
        plan.fact_tlist = ptr::null_mut();
        if !scope_matches(plan, ord)? || !key_filter(plan)? || !key_bound(plan)? {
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
            Some(step) if plan.why.is_null() => plan.why = sift_rs_scope_plan_topk_why(step),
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
fn add_topk_paths(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    input_rel: *mut HostRelOptInfo,
    out: *mut PgNode,
) -> Result<(), SiftError> {
    let Some((rtis, base_rels, target, limit, offset)) = plan_topk_precheck(root, input_rel.cast())? else {
        return Ok(());
    };
    // SAFETY: PostgreSQL passes the query that it plans.
    let given = unsafe { (scope.cast::<CSiftScopeOpsPrefix>().as_ref(), PgRef::<PlannerInfo>::from_raw(root.cast())) };
    let (Some(ops), Some(query)) = given else {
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
                && compile_topk(&mut plan, target, limit, offset)?
                && plan_topk_emit(&mut plan, root, out, target)?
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
pub unsafe fn sift_agg_scope_topk_paths(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    input_rel: *mut HostRelOptInfo,
    output_rel: *mut HostRelOptInfo,
) {
    unsafe { scope_pg_call((), || add_topk_paths(scope, root, input_rel, output_rel.cast())) }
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
            && pairs_col(plan, pairs_att)? == plan.leg.member
            && key_filter(plan)?
            && plan.spec.key_given
            && plan_int_keys_expr(plan.key_expr.cast())?;
        let mut keys = plan.key_expr.cast();
        if direct || (!plan.pairs_raw.is_null() && route_match_query(plan, ord, fact_att, pairs_att, &raw mut keys)?) {
            routed = Some((ord, keys));
            break;
        }
    }
    plan.close()?;
    Ok(routed)
}
#[derive(Debug)]
pub struct SiftAggScopeRouteKeyArgs<'a> {
    pub scope: *const sift_abi::handles::SiftScopeOps,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub fact: *mut sift_abi::HostRelOptInfo,
    pub pairs: *mut sift_abi::HostRelOptInfo,
    pub ix: *mut sift_abi::HostIndexOptInfo,
    pub fact_att: i16,
    pub pairs_att: i16,
    pub ord: &'a mut c_int,
    pub keys: &'a mut *mut sift_pg_sys::pg::Expr,
    pub summary: *mut u32,
}
pub unsafe fn sift_agg_scope_route_key(
    SiftAggScopeRouteKeyArgs {
        scope,
        root,
        fact,
        pairs,
        ix,
        fact_att,
        pairs_att,
        ord,
        keys,
        summary,
    }: SiftAggScopeRouteKeyArgs<'_>,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            if !plan_route_fact_ok(root, fact.cast())? {
                return Ok(false);
            }
            let Some(mut plan) = ScopePlan::from_host(scope, root, fact) else {
                return Ok(false);
            };
            (plan.pairs, plan.index) = (PgRef::from_raw(pairs.cast()), PgRef::from_raw(ix.cast()));
            plan.route = true;
            if !readable_pairs(&mut plan)? {
                return Ok(false);
            }
            let routed =
                route_find(&mut plan, fact_att, !summary.is_null(), |plan| routed_scope(plan, fact_att, pairs_att))?;
            let Some(((scope, routed_keys), index)) = routed else {
                return Ok(false);
            };
            (*ord, *keys) = (scope, routed_keys.cast());
            sift_pg_base::guard::write_opt(summary, index);
            Ok(true)
        })
    }
}
