use crate::plan::abi::scope::CScopePlan;
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::host::client;
use crate::plan::host::scope::summary;
use crate::plan::pb::refuse;
use crate::plan::pb::scope::{scope_open_rs, scope_table_usable_rs};
use crate::plan::scope::keys_cube::keys::{key_bound, key_filter, pairs_col, route_find, route_match_query};
use crate::plan::scope::match_driver::scope_matches;
use crate::plan::scope::matching::pairs::readable_pairs;
use crate::plan::scope::periods::cover::semi_ok;
use crate::plan::scope::pg_leaf::{list_nodes, rel_at, scope_pg_call};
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
use sift_pg_base::zero::FromZeros;
use sift_scope_plan::plan_core::is_int_oid;
fn compile_topk(plan: &mut CScopePlan, target: *mut PgNode, limit: c_int, offset: c_int) -> Result<bool, SiftError> {
    scope_open_rs(ptr::from_mut(plan).cast())?;
    let mut found = false;
    for ord in 0..summary::scope_count(ptr::from_mut(plan).cast())? as c_int {
        unsafe { reset_plan_spec(plan, ord) };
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
    summary::scope_close(ptr::from_mut(plan).cast())?;
    plan.spec.topk = found;
    plan.spec.limit = limit;
    plan.spec.offset = offset;
    plan.spec.ncols = plan.scan_spec.nkeys;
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
    let mut why = ptr::null::<c_char>();
    let pairs = rtis.iter().flat_map(|fact| rtis.iter().map(move |pairs| (*fact, *pairs)));
    for (fact_rti, pairs_rti) in pairs.filter(|(fact, pairs)| fact != pairs) {
        let fact = rel_at(root.cast(), fact_rti)?;
        let mut plan = CScopePlan {
            scope: scope.cast(),
            root,
            fact: fact.cast(),
            pairs: rel_at(root.cast(), pairs_rti)?.cast(),
            ..FromZeros::new_zeroed()
        };
        if !plan_topk_pair_ok(&mut plan, base_rels, target, rtis.len() as i32)? {
            continue;
        }
        let indexes = list_nodes(client::read::relopt_indexlist(fact).cast());
        for index in iter::once(None).chain(indexes.map(Some)) {
            let candidate = (&raw mut plan).cast();
            let usable = match index {
                None => scope_table_usable_rs(candidate)?,
                Some(index) => {
                    plan.table_opfamily = ptr::null();
                    summary::scope_candidate(candidate, fact, index)? != 0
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
    plan: &mut CScopePlan,
    fact_att: i16,
    pairs_att: i16,
) -> Result<Option<(c_int, *mut PgNode)>, SiftError> {
    scope_open_rs(ptr::from_mut(plan).cast())?;
    let mut routed = None;
    for ord in 0..summary::scope_count(ptr::from_mut(plan).cast())? as c_int {
        unsafe { reset_plan_spec(plan, ord) };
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
    summary::scope_close(ptr::from_mut(plan).cast())?;
    Ok(routed)
}
#[derive(Debug)]
pub struct SiftAggScopeRouteKeyArgs {
    pub scope: *const sift_abi::handles::SiftScopeOps,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub fact: *mut sift_abi::HostRelOptInfo,
    pub pairs: *mut sift_abi::HostRelOptInfo,
    pub ix: *mut sift_abi::HostIndexOptInfo,
    pub fact_att: i16,
    pub pairs_att: i16,
    pub ord: *mut c_int,
    pub keys: *mut *mut sift_abi::handles::Expr,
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
    }: SiftAggScopeRouteKeyArgs,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            if !plan_route_fact_ok(root, fact.cast())? {
                return Ok(false);
            }
            let mut plan = CScopePlan {
                scope: scope.cast(),
                root,
                fact: fact.cast(),
                pairs: pairs.cast(),
                index: ix.cast(),
                route: true,
                ..FromZeros::new_zeroed()
            };
            if !readable_pairs(&mut plan)? {
                return Ok(false);
            }
            route_find(&mut plan, ix.cast(), fact_att, summary, |plan| {
                let routed = routed_scope(plan, fact_att, pairs_att)?;
                if let Some((scope, routed_keys)) = routed {
                    *ord = scope;
                    *keys = routed_keys.cast();
                }
                Ok(routed.is_some())
            })
        })
    }
}
