use crate::planner_maintenance::plan::ast::{
    PlanList, PlanNode, PlanRel, PlanRoot, SIFT_MODE_RANKED, SIFT_NPRIV, SIFT_PRIV_K, SIFT_PRIV_MODE, copy_object,
    idx_info, list_append, list_copy_head, node_inspect, plan_live,
};
use crate::planner_maintenance::plan::attr::filter_plan_deps;
use crate::planner_maintenance::plan_match::{
    cuts_from_above, param_limits, reads_score_of, rel_secured, scan_match_clause, score_exprs, score_walker_collect,
};
use crate::planner_maintenance::{host, planner, planner_costs};
use core::ptr;
use sift_bm25::planner_rules::plan_use_limit_params;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
/* ---- CustomScan Plan builders (`bm25_plan_path.c` lines 660-805) ---- */
pub(crate) fn score_outputs<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    tlist: PlanList<'a>,
) -> Result<PlanList<'a>, SiftError> {
    let mut tlist = tlist;
    for e in score_exprs(root, rel)?.iter().flatten() {
        tlist = planner::append_target(tlist, e)?;
    }
    Ok(tlist)
}
pub(crate) fn plan_scan<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    best: PlanNode<'a>,
    tlist: PlanList<'a>,
    clauses: PlanList<'a>,
    custom_plans: PlanList<'a>,
) -> Result<PlanNode<'a>, SiftError> {
    let root_p = root.as_ptr().cast();
    let bpi = node_inspect(best.as_ptr().cast());
    let bpriv = unsafe { PlanList::from_raw(bpi.detail.cast()) };
    let idx_oid = node_inspect(bpriv.get(0).as_ptr().cast::<sift_abi::PgNode>()).value as u32;
    let ri = host::rel_info(rel);
    let relid = ri.relid;
    let Some(ii) = ri.indexes.iter().flatten().find(|&index| idx_info(index).oid as u32 == idx_oid) else {
        return Err(SiftError::invariant(format!("sift: index {idx_oid} is not an index of the planned relation")));
    };
    let keys = bpriv.get((SIFT_NPRIV + 1) as usize).as_ptr().cast::<sift_abi::PgNode>();
    let mode = node_inspect(bpriv.get(SIFT_PRIV_MODE as usize).as_ptr().cast::<sift_abi::PgNode>()).value as i32;
    let k = node_inspect(bpriv.get(SIFT_PRIV_K as usize).as_ptr().cast::<sift_abi::PgNode>()).value as i64;
    let ranked = mode == SIFT_MODE_RANKED;
    let mut residual = ptr::null_mut();
    let mut cuts = ptr::null_mut();
    for rinfo in clauses.iter().flatten() {
        if scan_match_clause(root, rinfo, ii, ranked)?.is_some() {
            continue;
        }
        let cl = node_inspect(rinfo.as_ptr().cast()).child;
        // SAFETY: `cl` is the live clause inside `RestrictInfo`.
        if reads_score_of(unsafe { PlanNode::from_raw(cl.cast()) }, relid)? {
            cuts = list_append(cuts, rinfo.as_ptr().cast())?;
        } else {
            residual = list_append(residual, rinfo.as_ptr().cast())?;
        }
    }
    // SAFETY: `residual` and `cuts` are NIL or live planner lists.
    let (residual_l, cuts_l) = unsafe { (PlanList::from_raw(residual.cast()), PlanList::from_raw(cuts.cast())) };
    let res_exprs = planner::actual_clauses(residual_l)?;
    let cut_exprs = planner::actual_clauses(cuts_l)?;
    let out_tlist = score_outputs(root, rel, tlist)?.as_ptr().cast();
    let mut sscores = score_exprs(root, rel)?;
    // SAFETY: `cut_exprs` is NIL or a live list (which is a `Node`).
    sscores = score_walker_collect(unsafe { PlanNode::from_raw(cut_exprs.as_ptr().cast()) }, relid, sscores)?;
    // SAFETY: `keys` is NIL or a live list of key expressions.
    let keys_l = unsafe { PlanList::from_raw(keys.cast()) };
    let scan_tl = planner_costs::build_scan_tlist(rel, res_exprs, keys_l, cut_exprs, sscores)?.as_ptr().cast();
    let cpriv = list_copy_head(bpriv.as_ptr().cast(), SIFT_NPRIV as usize)?;
    let qpk = crate::planner_maintenance::plan::ast::root_info(root_p).pathkeys;
    let use_lp = plan_use_limit_params(cuts_from_above(cuts_l, relid)?, k, mode, !bpi.child.is_null(), !qpk.is_null());
    let lp = if use_lp { param_limits(root)? } else { PlanList::NIL };
    let mut cexprs = ptr::null_mut();
    cexprs = list_append(cexprs, copy_object(bpriv.get(SIFT_NPRIV as usize).as_ptr().cast::<sift_abi::PgNode>())?)?;
    cexprs = list_append(cexprs, res_exprs.as_ptr().cast())?;
    cexprs = list_append(cexprs, lp.as_ptr().cast())?;
    cexprs = list_append(cexprs, copy_object(keys)?)?;
    cexprs = list_append(cexprs, cut_exprs.as_ptr().cast())?;
    cexprs =
        list_append(cexprs, copy_object(bpriv.get((SIFT_NPRIV + 2) as usize).as_ptr().cast::<sift_abi::PgNode>())?)?;
    if rel_secured(root, rel)? {
        cexprs = list_append(cexprs, ptr::null_mut())?;
    }
    let cs = host::custom_scan(
        root_p,
        out_tlist,
        scan_tl,
        cpriv,
        cexprs,
        custom_plans.as_ptr().cast(),
        u64::from(relid),
        u64::from(idx_oid),
        bpi.oid,
        false,
    )?;
    if !custom_plans.is_empty() {
        let child_bm = node_inspect(cs).lists;
        if !child_bm.is_null() {
            // SAFETY: first element of `child_bm` is a live `Plan` node.
            filter_plan_deps(root, unsafe { PlanList::from_raw(child_bm.cast()) }.get(0))?;
        }
    }
    // SAFETY: `host::custom_scan` returns a live `CustomScan` node in the planner context.
    unsafe { plan_live(cs) }
}
pub(crate) fn plan_count<'a>(
    root: PlanRoot<'a>,
    best: PlanNode<'a>,
    tlist: PlanList<'a>,
) -> Result<PlanNode<'a>, SiftError> {
    let bpi = node_inspect(best.as_ptr().cast());
    let bpriv = unsafe { PlanList::from_raw(bpi.detail.cast()) };
    let idx_oid = node_inspect(bpriv.get(0).as_ptr().cast::<sift_abi::PgNode>()).value as u32;
    let mut cpriv = list_copy_head(bpriv.as_ptr().cast(), SIFT_NPRIV as usize)?;
    cpriv = list_append(cpriv, copy_object(bpriv.get((SIFT_NPRIV + 3) as usize).as_ptr().cast::<sift_abi::PgNode>())?)?;
    cpriv = list_append(cpriv, copy_object(bpriv.get((SIFT_NPRIV + 4) as usize).as_ptr().cast::<sift_abi::PgNode>())?)?;
    let mut cexprs = ptr::null_mut();
    cexprs = list_append(cexprs, copy_object(bpriv.get(SIFT_NPRIV as usize).as_ptr().cast::<sift_abi::PgNode>())?)?;
    for _ in 0..4 {
        cexprs = list_append(cexprs, ptr::null_mut())?;
    }
    cexprs =
        list_append(cexprs, copy_object(bpriv.get((SIFT_NPRIV + 2) as usize).as_ptr().cast::<sift_abi::PgNode>())?)?;
    let tl = tlist.as_ptr().cast();
    let cs = host::custom_scan(
        root.as_ptr().cast(),
        tl,
        tl,
        cpriv,
        cexprs,
        ptr::null_mut(),
        0,
        u64::from(idx_oid),
        bpi.oid,
        true,
    )?;
    // SAFETY: `host::custom_scan` returns a live `CustomScan` node in the planner context.
    unsafe { plan_live(cs) }
}
