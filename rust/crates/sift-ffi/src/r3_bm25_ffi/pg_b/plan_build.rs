//! CustomScan plan builders (`sift_plan_scan`, `sift_plan_count`, `score_outputs`).

use core::ffi::c_void;
use core::ptr;

use sift_bm25::planner_cost::{
    ScanPathCostIn, bounds_tie, compute_count_path_costs, compute_keyed_path_costs,
    compute_push_window, compute_scan_path_costs, generic_query_sel as rs_generic_query_sel,
    scan_cost_docs_math, scan_workers_admit,
};
use sift_bm25::planner_math::compute_bm25_index_work;
use sift_bm25::planner_rules::plan_use_limit_params;
use sift_host::SiftError;

use super::plan_ast::{
    NT_OPEXPR, SIFT_ATTR_MAXCOLS, SIFT_MODE_COUNT, SIFT_MODE_RANKED, SIFT_NPRIV, SIFT_PRIV_GATE,
    SIFT_PRIV_GATE_TO, SIFT_PRIV_K, SIFT_PRIV_MODE, bms_is_singleton, copy_object, idx_info,
    list_append, list_append_unique, list_concat, list_copy, list_copy_head, list_len, list_nth,
    make_float8_const, make_int4_const, make_int8_const, make_oid_const, node_inspect,
    planner_globals, rel_info,
};
use super::plan_attr::{FilterEst, filter_estimate, filter_plan_deps};
use super::plan_match::{
    KeyedOrder, cuts_from_above, is_partition, param_limits, reads_score_of, rel_secured,
    scan_limit, scan_match_clause, score_exprs, score_walker_collect,
};
use super::{Bm25PgCall, pg_op};

/* ---- CustomScan Plan builders (`bm25_plan_path.c` lines 660-805) ---- */

pub(crate) fn score_outputs(
    root: *mut c_void,
    rel: *mut c_void,
    mut tlist: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let scores = score_exprs(root, rel)?;
    let n = list_len(scores)?;
    for i in 0..n {
        let e = list_nth(scores, i)?;
        tlist = pg_op(24, 0, |c| {
            c.p[0] = tlist;
            c.p[1] = e;
        })?
        .p[0];
    }
    Ok(tlist)
}

pub(crate) fn plan_scan(
    root: *mut c_void,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    custom_plans: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let bpi = node_inspect(best)?;
    let bpriv = bpi.p[2];
    let idx_oid = node_inspect(list_nth(bpriv, 0)?)?.u[1] as u32;
    let ri = rel_info(rel, 0)?;
    let relid = ri.u[0] as u32;
    let mut ii = ptr::null_mut();
    for i in 0..list_len(ri.p[2])? {
        let cand_ii = list_nth(ri.p[2], i)?;
        if idx_info(cand_ii)?.u[0] as u32 == idx_oid {
            ii = cand_ii;
            break;
        }
    }
    if ii.is_null() {
        return Err(SiftError::Invariant {
            msg: format!("sift: index {idx_oid} is not an index of the planned relation"),
        });
    }
    let keys = list_nth(bpriv, (SIFT_NPRIV + 1) as usize)?;
    let mode = node_inspect(list_nth(bpriv, SIFT_PRIV_MODE as usize)?)?.u[1] as i32;
    let k = node_inspect(list_nth(bpriv, SIFT_PRIV_K as usize)?)?.u[1] as i64;
    let ranked = mode == SIFT_MODE_RANKED;
    let mut residual = ptr::null_mut();
    let mut cuts = ptr::null_mut();
    let nc = list_len(clauses)?;
    for i in 0..nc {
        let rinfo = list_nth(clauses, i)?;
        if scan_match_clause(root, rinfo, ii, ranked)?.is_some() {
            continue;
        }
        let cl = node_inspect(rinfo)?.p[1];
        if reads_score_of(cl, relid)? {
            cuts = list_append(cuts, rinfo)?;
        } else {
            residual = list_append(residual, rinfo)?;
        }
    }
    let res_exprs = pg_op(23, 15, |c| c.p[0] = residual)?.p[1];
    let cut_exprs = pg_op(23, 15, |c| c.p[0] = cuts)?.p[1];
    let out_tlist = score_outputs(root, rel, tlist)?;
    let mut sscores = score_exprs(root, rel)?;
    sscores = score_walker_collect(cut_exprs, relid, sscores)?;
    let scan_tl = pg_op(24, 1, |c| {
        c.p[0] = rel;
        c.p[1] = res_exprs;
        c.p[2] = keys;
        c.p[3] = cut_exprs;
        c.p[4] = sscores;
    })?
    .p[5];
    let cpriv = list_copy_head(bpriv, SIFT_NPRIV as usize)?;
    let qpk = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .p[6];
    let use_lp = plan_use_limit_params(
        cuts_from_above(cuts, relid)?,
        k,
        mode,
        !bpi.p[1].is_null(),
        !qpk.is_null(),
    );
    let lp = if use_lp {
        param_limits(root)?
    } else {
        ptr::null_mut()
    };
    let mut cexprs = ptr::null_mut();
    cexprs = list_append(cexprs, copy_object(list_nth(bpriv, SIFT_NPRIV as usize)?)?)?;
    cexprs = list_append(cexprs, res_exprs)?;
    cexprs = list_append(cexprs, lp)?;
    cexprs = list_append(cexprs, copy_object(keys)?)?;
    cexprs = list_append(cexprs, cut_exprs)?;
    cexprs = list_append(
        cexprs,
        copy_object(list_nth(bpriv, (SIFT_NPRIV + 2) as usize)?)?,
    )?;
    if rel_secured(root, rel)? {
        cexprs = list_append(cexprs, ptr::null_mut())?;
    }
    let cs = pg_op(24, 2, |c| {
        c.p[0] = root;
        c.p[1] = out_tlist;
        c.p[2] = scan_tl;
        c.p[3] = cpriv;
        c.p[4] = cexprs;
        c.p[5] = custom_plans;
        c.u[0] = u64::from(relid);
        c.u[1] = u64::from(idx_oid);
        c.u[2] = bpi.u[0];
        c.b[0] = false;
    })?
    .p[6];
    if !custom_plans.is_null() {
        let child_bm = node_inspect(cs)?.p[4];
        if !child_bm.is_null() {
            filter_plan_deps(root, list_nth(child_bm, 0)?)?;
        }
    }
    Ok(cs)
}

pub(crate) fn plan_count(
    root: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let bpi = node_inspect(best)?;
    let bpriv = bpi.p[2];
    let idx_oid = node_inspect(list_nth(bpriv, 0)?)?.u[1] as u32;
    let mut cpriv = list_copy_head(bpriv, SIFT_NPRIV as usize)?;
    cpriv = list_append(
        cpriv,
        copy_object(list_nth(bpriv, (SIFT_NPRIV + 3) as usize)?)?,
    )?;
    cpriv = list_append(
        cpriv,
        copy_object(list_nth(bpriv, (SIFT_NPRIV + 4) as usize)?)?,
    )?;
    let mut cexprs = ptr::null_mut();
    cexprs = list_append(cexprs, copy_object(list_nth(bpriv, SIFT_NPRIV as usize)?)?)?;
    for _ in 0..4 {
        cexprs = list_append(cexprs, ptr::null_mut())?;
    }
    cexprs = list_append(
        cexprs,
        copy_object(list_nth(bpriv, (SIFT_NPRIV + 2) as usize)?)?,
    )?;
    Ok(pg_op(24, 2, |c| {
        c.p[0] = root;
        c.p[1] = tlist;
        c.p[2] = tlist;
        c.p[3] = cpriv;
        c.p[4] = cexprs;
        c.p[5] = ptr::null_mut();
        c.u[0] = 0;
        c.u[1] = u64::from(idx_oid);
        c.u[2] = bpi.u[0];
        c.b[0] = true;
    })?
    .p[6])
}
