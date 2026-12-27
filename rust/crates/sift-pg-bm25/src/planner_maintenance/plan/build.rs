//! CustomScan plan builders (`sift_plan_scan`, `sift_plan_count`, `score_outputs`).

use crate::planner_maintenance::host;
use crate::planner_maintenance::planner;
use crate::planner_maintenance::planner_costs;
use core::ptr;

use sift_bm25::planner_rules::plan_use_limit_params;
use sift_host::SiftError;

use crate::planner_maintenance::plan::ast::SIFT_MODE_RANKED;
use crate::planner_maintenance::plan::ast::SIFT_NPRIV;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_K;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_MODE;
use crate::planner_maintenance::plan::ast::copy_object;
use crate::planner_maintenance::plan::ast::idx_info;
use crate::planner_maintenance::plan::ast::list_append;
use crate::planner_maintenance::plan::ast::list_copy_head;
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::node_inspect;
use crate::planner_maintenance::plan::attr::filter_plan_deps;
use crate::planner_maintenance::plan_match::cuts_from_above;
use crate::planner_maintenance::plan_match::param_limits;
use crate::planner_maintenance::plan_match::reads_score_of;
use crate::planner_maintenance::plan_match::rel_secured;
use crate::planner_maintenance::plan_match::scan_match_clause;
use crate::planner_maintenance::plan_match::score_exprs;
use crate::planner_maintenance::plan_match::score_walker_collect;

/* ---- CustomScan Plan builders (`bm25_plan_path.c` lines 660-805) ---- */

pub(crate) fn score_outputs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    mut tlist: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let scores = score_exprs(root, rel)?;
    let n = list_len(scores);
    for i in 0..n {
        let e = list_nth(scores, i);
        tlist = planner::append_target(tlist, e)?;
    }
    Ok(tlist)
}

pub(crate) fn plan_scan(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    best: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgList,
    clauses: *mut sift_abi::PgList,
    custom_plans: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let bpi = node_inspect(best);
    let bpriv = bpi.detail;
    let idx_oid = node_inspect(list_nth(bpriv.cast(), 0)).value as u32;
    let ri = host::rel_info(rel);
    let relid = ri.relid as u32;
    let mut ii = ptr::null_mut();
    for i in 0..list_len(ri.indexes) {
        let cand_ii = list_nth(ri.indexes, i);
        if idx_info(cand_ii.cast()).oid as u32 == idx_oid {
            ii = cand_ii;
            break;
        }
    }
    if ii.is_null() {
        return Err(SiftError::Invariant {
            msg: format!("sift: index {idx_oid} is not an index of the planned relation"),
        });
    }
    let keys = list_nth(bpriv.cast(), (SIFT_NPRIV + 1) as usize);
    let mode = node_inspect(list_nth(bpriv.cast(), SIFT_PRIV_MODE as usize)).value as i32;
    let k = node_inspect(list_nth(bpriv.cast(), SIFT_PRIV_K as usize)).value as i64;
    let ranked = mode == SIFT_MODE_RANKED;
    let mut residual = ptr::null_mut();
    let mut cuts = ptr::null_mut();
    let nc = list_len(clauses);
    for i in 0..nc {
        let rinfo = list_nth(clauses, i);
        if scan_match_clause(root, rinfo, ii.cast(), ranked)?.is_some() {
            continue;
        }
        let cl = node_inspect(rinfo).child;
        if reads_score_of(cl, relid)? {
            cuts = list_append(cuts, rinfo)?;
        } else {
            residual = list_append(residual, rinfo)?;
        }
    }
    let res_exprs = planner::actual_clauses(residual)?;
    let cut_exprs = planner::actual_clauses(cuts)?;
    let out_tlist = score_outputs(root, rel, tlist)?;
    let mut sscores = score_exprs(root, rel)?;
    sscores = score_walker_collect(cut_exprs, relid, sscores)?;
    let scan_tl =
        planner_costs::build_scan_tlist(rel.cast(), res_exprs, keys.cast(), cut_exprs, sscores)?;
    let cpriv = list_copy_head(bpriv.cast(), SIFT_NPRIV as usize)?;
    let qpk = crate::planner_maintenance::plan::ast::root_info(root).pathkeys;
    let use_lp = plan_use_limit_params(
        cuts_from_above(cuts, relid)?,
        k,
        mode,
        !bpi.child.is_null(),
        !qpk.is_null(),
    );
    let lp = if use_lp {
        param_limits(root)?
    } else {
        ptr::null_mut()
    };
    let mut cexprs = ptr::null_mut();
    cexprs = list_append(
        cexprs,
        copy_object(list_nth(bpriv.cast(), SIFT_NPRIV as usize))?,
    )?;
    cexprs = list_append(cexprs, res_exprs)?;
    cexprs = list_append(cexprs, lp.cast())?;
    cexprs = list_append(cexprs, copy_object(keys)?)?;
    cexprs = list_append(cexprs, cut_exprs)?;
    cexprs = list_append(
        cexprs,
        copy_object(list_nth(bpriv.cast(), (SIFT_NPRIV + 2) as usize))?,
    )?;
    if rel_secured(root, rel)? {
        cexprs = list_append(cexprs, ptr::null_mut())?;
    }
    let cs = host::custom_scan(
        root,
        out_tlist,
        scan_tl,
        cpriv,
        cexprs,
        custom_plans.cast(),
        u64::from(relid),
        u64::from(idx_oid),
        bpi.oid,
        false,
    )?;
    if !custom_plans.is_null() {
        let child_bm = node_inspect(cs).lists;
        if !child_bm.is_null() {
            filter_plan_deps(root, list_nth(child_bm, 0))?;
        }
    }
    Ok(cs)
}

pub(crate) fn plan_count(
    root: *mut sift_abi::HostPlannerInfo,
    best: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let bpi = node_inspect(best);
    let bpriv = bpi.detail;
    let idx_oid = node_inspect(list_nth(bpriv.cast(), 0)).value as u32;
    let mut cpriv = list_copy_head(bpriv.cast(), SIFT_NPRIV as usize)?;
    cpriv = list_append(
        cpriv,
        copy_object(list_nth(bpriv.cast(), (SIFT_NPRIV + 3) as usize))?,
    )?;
    cpriv = list_append(
        cpriv,
        copy_object(list_nth(bpriv.cast(), (SIFT_NPRIV + 4) as usize))?,
    )?;
    let mut cexprs = ptr::null_mut();
    cexprs = list_append(
        cexprs,
        copy_object(list_nth(bpriv.cast(), SIFT_NPRIV as usize))?,
    )?;
    for _ in 0..4 {
        cexprs = list_append(cexprs, ptr::null_mut())?;
    }
    cexprs = list_append(
        cexprs,
        copy_object(list_nth(bpriv.cast(), (SIFT_NPRIV + 2) as usize))?,
    )?;
    Ok(host::custom_scan(
        root,
        tlist,
        tlist,
        cpriv,
        cexprs,
        ptr::null_mut(),
        0,
        u64::from(idx_oid),
        bpi.oid,
        true,
    )?)
}
