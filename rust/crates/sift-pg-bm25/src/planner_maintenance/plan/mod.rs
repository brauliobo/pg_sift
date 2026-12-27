//! BM25 planner hooks (rel pathlist, join pathlist, upper paths, score planner)
//! and post-planning plan walks (migrated from `bm25_plan.c` and `bm25_plan_post.c`).

pub mod ast;
pub mod attr;
pub mod build;
pub mod path;
use super::hook_dispatch;
use super::host;
use super::planner_costs;
use crate::planner_maintenance::planner;
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_bm25::planner_rules::{
    planner_late_quals_k, planner_match_groups, post_returning_score_idx,
};
use sift_host::SiftError;

use super::plan_match::{
    cuts_from_above, is_partition, is_score_expr, joined_limit, keyed_order, param_limits,
    query_limit, reads_score_of, rel_secured, scan_limit, scan_match_clause, score_exprs,
    score_walker_collect, sorted_by_score, tie_node,
};
use crate::planner_maintenance::plan::ast::NT_AGGREF;
use crate::planner_maintenance::plan::ast::NT_APPEND;
use crate::planner_maintenance::plan::ast::NT_APPENDPATH;
use crate::planner_maintenance::plan::ast::NT_BITMAPAND;
use crate::planner_maintenance::plan::ast::NT_BITMAPHEAPSCAN;
use crate::planner_maintenance::plan::ast::NT_BITMAPINDEXSCAN;
use crate::planner_maintenance::plan::ast::NT_CONST;
use crate::planner_maintenance::plan::ast::NT_CUSTOMPATH;
use crate::planner_maintenance::plan::ast::NT_CUSTOMSCAN;
use crate::planner_maintenance::plan::ast::NT_FUNCEXPR;
use crate::planner_maintenance::plan::ast::NT_GATHERPATH;
use crate::planner_maintenance::plan::ast::NT_MERGEAPPEND;
use crate::planner_maintenance::plan::ast::NT_MERGEAPPENDPATH;
use crate::planner_maintenance::plan::ast::NT_MODIFYTABLE;
use crate::planner_maintenance::plan::ast::NT_OPEXPR;
use crate::planner_maintenance::plan::ast::NT_PROJECTIONPATH;
use crate::planner_maintenance::plan::ast::NT_SORTPATH;
use crate::planner_maintenance::plan::ast::NT_SUBQUERYSCAN;
use crate::planner_maintenance::plan::ast::NT_TARGETENTRY;
use crate::planner_maintenance::plan::ast::SIFT_MODE_RANKED;
use crate::planner_maintenance::plan::ast::SIFT_MODE_UNORDERED;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_MODE;
use crate::planner_maintenance::plan::ast::SIFT_PUSHDOWN_FORCE;
use crate::planner_maintenance::plan::ast::bms_is_member;
use crate::planner_maintenance::plan::ast::bms_is_singleton;
use crate::planner_maintenance::plan::ast::bms_is_subset;
use crate::planner_maintenance::plan::ast::catalog_oids;
use crate::planner_maintenance::plan::ast::list_append;
use crate::planner_maintenance::plan::ast::list_concat_unique;
use crate::planner_maintenance::plan::ast::list_delete_ptr;
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::node_equal;
use crate::planner_maintenance::plan::ast::node_inspect;
use crate::planner_maintenance::plan::ast::planner_globals;
use crate::planner_maintenance::plan::ast::root_info;
use crate::planner_maintenance::plan::ast::strip_relabel;
use crate::planner_maintenance::plan::attr::filter_bitmap_path;
use crate::planner_maintenance::plan::attr::scan_attr_tests;
use crate::planner_maintenance::plan::attr::scan_include_col;
use crate::planner_maintenance::plan::attr::scan_semi_tests;
use crate::planner_maintenance::plan::path::ScanCand;
use crate::planner_maintenance::plan::path::add_parallel_count;
use crate::planner_maintenance::plan::path::add_scan_paths;
use crate::planner_maintenance::plan::path::any_list_too_long;
use crate::planner_maintenance::plan::path::cheaper;
use crate::planner_maintenance::plan::path::count_path;
use crate::planner_maintenance::plan::path::keyed_path;
use crate::planner_maintenance::plan::path::late_quals;
use crate::planner_maintenance::plan::path::scan_est;
use crate::planner_maintenance::plan::path::unknown_query_path;

use sift_pg_base::abi::consts::{RELKIND_MATVIEW, RELKIND_RELATION};
const UPPERREL_ORDERED: i64 = 6;

fn split_quals(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ii: *mut sift_abi::HostIndexOptInfo,
    ranked: bool,
) -> Result<Option<ScanCand>, SiftError> {
    let cat = catalog_oids()?;
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii);
    if idx.am as u32 != cat.am || idx.hypothetical || (!idx.predicate.is_null() && !idx.pred_ok) {
        return Ok(None);
    }
    let mut cand = ScanCand {
        index: ii,
        ..ScanCand::default()
    };
    let br = host::rel_info(rel).restricts;
    let n = list_len(br);
    for i in 0..n {
        let rinfo = list_nth(br, i);
        if let Some(q) = scan_match_clause(root, rinfo, ii, ranked)? {
            cand.queries = list_append(cand.queries, q)?;
        } else {
            cand.residual = list_append(cand.residual, rinfo)?;
        }
    }
    if cand.queries.is_null() {
        return Ok(None);
    }
    if idx.columns > idx.nkeys {
        let (attr, params, asel, aall) = scan_attr_tests(root, rel, ii, cand.residual)?;
        cand.attr = attr;
        cand.attr_params = params;
        cand.attr_sel = asel;
        cand.attr_all = aall;
        if ranked {
            let (semi, srels, ssel) = scan_semi_tests(root, rel, ii)?;
            cand.semi = semi;
            cand.semi_rels = srels;
            cand.attr_sel *= ssel;
        }
    }
    Ok(Some(cand))
}

fn score_cutoffs(rel: *mut sift_abi::HostRelOptInfo) -> Result<*mut sift_abi::PgList, SiftError> {
    let ri = host::rel_info(rel);
    let relid = ri.relid as u32;
    let mut cuts = ptr::null_mut();
    for i in 0..list_len(ri.restricts) {
        let rinfo = list_nth(ri.restricts, i);
        if reads_score_of(node_inspect(rinfo).child, relid)? {
            cuts = list_append(cuts, rinfo)?;
        }
    }
    Ok(cuts)
}

fn reads_max_score(relid: u32, scores: *mut sift_abi::PgList) -> Result<bool, SiftError> {
    let n = list_len(scores);
    for i in 0..n {
        if is_score_expr(list_nth(scores, i), relid)? == Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn bm25_scans_only(mut path: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    loop {
        let pi = node_inspect(path);
        if pi.tag == NT_PROJECTIONPATH {
            path = pi.child;
            continue;
        }
        if pi.tag == NT_CUSTOMPATH {
            return Ok(pi.kind == 1 || pi.kind == 4);
        }
        if pi.tag == NT_APPENDPATH || pi.tag == NT_MERGEAPPENDPATH {
            let subs = pi.child;
            let n = list_len(subs.cast());
            if n == 0 {
                return Ok(false);
            }
            for i in 0..n {
                if !bm25_scans_only(list_nth(subs.cast(), i))? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        return Ok(false);
    }
}

fn is_append(path: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let t = node_inspect(path).tag;
    Ok(t == NT_APPENDPATH || t == NT_MERGEAPPENDPATH)
}

fn carry_scores(
    path: *mut sift_abi::PgNode,
    scores: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    let n = list_len(scores);
    for i in 0..n {
        hook_dispatch::add_target(path, list_nth(scores, i))?;
    }
    Ok(())
}

fn carry_parent_scores(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    let scores = score_exprs(root, rel)?;
    let plist = host::rel_paths(rel).paths;
    let n = list_len(plist);
    for i in 0..n {
        let p = list_nth(plist, i);
        if is_append(p)? && bm25_scans_only(p)? {
            carry_scores(p, scores)?;
        }
    }
    Ok(())
}

fn join_scores(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    scored: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let jrelids = host::rel_info(joinrel).relids;
    let mut scores = ptr::null_mut();
    let n = list_len(scored);
    for i in 0..n {
        let r = list_nth(scored, i);
        let rid = host::rel_info(r.cast()).relid as i32;
        if bms_is_member(rid, jrelids)? {
            scores = list_concat_unique(scores, score_exprs(root, r.cast())?)?;
        }
    }
    Ok(scores)
}

fn carry_join_scores(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    scored: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    let scores = join_scores(root, joinrel, scored)?;
    if scores.is_null() {
        return Ok(());
    }
    let pl = host::rel_paths(joinrel);
    for list in [pl.paths, pl.partial] {
        let n = list_len(list);
        for i in 0..n {
            let p = list_nth(list, i);
            if !is_append(p)? {
                carry_scores(p, scores)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn set_join_pathlist(
    root: *mut sift_abi::HostPlannerInfo,
    joinrel: *mut sift_abi::HostRelOptInfo,
    outerrel: *mut sift_abi::HostRelOptInfo,
    innerrel: *mut sift_abi::HostRelOptInfo,
    jointype: i32,
    extra: *mut c_void,
) -> Result<(), SiftError> {
    let js = hook_dispatch::join_sources(
        root,
        joinrel.cast(),
        outerrel,
        innerrel,
        extra,
        i64::from(jointype),
    )?;
    let scored = js.scored;
    let no_scores = join_scores(root, joinrel, scored)?.is_null();
    planner_costs::join_agg_paths(
        root,
        joinrel.cast(),
        outerrel,
        innerrel,
        extra,
        js.op_rels,
        i64::from(jointype),
        no_scores,
        js.aggregate,
    )?;
    let all_baserels = root_info(root).baserels;
    let jrelids = host::rel_info(joinrel).relids;
    if !scored.is_null() && !bms_is_subset(all_baserels, jrelids)? {
        carry_join_scores(root, joinrel, scored)?;
    }
    Ok(())
}

pub(crate) fn set_rel_pathlist(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rti: u32,
    rte: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let pre = planner_costs::rel_agg_paths(root, rel.cast(), rte, u64::from(rti))?;
    let (rtekind, relkind, reloptkind, cmd) = (pre.rtekind, pre.relkind, pre.kind, pre.command);
    let (inh, dummy, has_ret, has_rowmarks) =
        (pre.inherit, pre.dummy, pre.has_returning, pre.rowmarks);
    let cat = catalog_oids()?;
    if rtekind != i64::from(pg_layout().rte_relation)
        || pre.sample != 0
        || (reloptkind != i64::from(pg_layout().relopt_baserel)
            && reloptkind != i64::from(pg_layout().relopt_other_member_rel))
        || cat.am == 0
    {
        return Ok(());
    }
    if has_ret && cmd == i64::from(pg_layout().cmd_merge) {
        let scores = score_exprs(root, rel)?;
        let found = score_walker_collect(pre.returning, rti, scores)?;
        if !found.is_null() {
            planner::score_error(0u64, 0)?;
        }
    }
    if inh {
        carry_parent_scores(root, rel)?;
        return Ok(());
    }
    if (relkind != i64::from(RELKIND_RELATION) && relkind != i64::from(RELKIND_MATVIEW)) || dummy {
        return Ok(());
    }
    let scores = score_exprs(root, rel)?;
    if is_partition(rel)? && reads_max_score(rti, scores)? {
        planner::score_error(0u64, 1)?;
    }
    let cuts = score_cutoffs(rel)?;
    let pk = sorted_by_score(root, rel)?;
    let ranked = pk.is_some();
    let only_best = ranked || !scores.is_null() || !cuts.is_null();
    if !only_best && !planner::touches_sift(root)? {
        return Ok(());
    }
    let g = planner_globals();
    let ko = if only_best
        && !ranked
        && cuts.is_null()
        && !is_partition(rel)?
        && !reads_max_score(rti, scores)?
        && (query_limit(root)? > 0 || !param_limits(root)?.is_null())
        && !rel_secured(root, rel)?
    {
        keyed_order(root, rel)?
    } else {
        None
    };
    if !only_best
        && (cmd == i64::from(pg_layout().cmd_update)
            || cmd == i64::from(pg_layout().cmd_delete)
            || cmd == i64::from(pg_layout().cmd_merge)
            || has_rowmarks)
    {
        return Ok(());
    }
    if g.rls_scores && reads_max_score(rti, scores)? && rel_secured(root, rel)? {
        planner::score_error(pre.oid, 2)?;
    }
    let mut filter = ptr::null_mut();
    let mut filter_looked = false;
    let mut best = ptr::null_mut();
    let mut best_partial = ptr::null_mut();
    let mut best_keyed = ptr::null_mut();
    let all_baserels = crate::planner_maintenance::plan::ast::root_info(root).baserels;
    let single_rel = bms_is_singleton(all_baserels)?;
    let mode = if only_best {
        SIFT_MODE_RANKED
    } else {
        SIFT_MODE_UNORDERED
    };
    let pathkeys = match pk {
        Some(p) => list_append(ptr::null_mut(), p)?,
        None => ptr::null_mut(),
    };
    if g.enable_scan {
        let idxlist = host::rel_info(rel).indexes;
        let ni = list_len(idxlist);
        for i in 0..ni {
            let ii = list_nth(idxlist, i);
            let Some(mut cand) = split_quals(root, rel, ii.cast(), only_best)? else {
                continue;
            };
            let k0 = if cuts_from_above(cuts, rti)? {
                0
            } else {
                scan_limit(root, ranked)?
            };
            let mut k = k0;
            let parallel = (mode == SIFT_MODE_UNORDERED || (ranked && k > 0 && single_rel))
                && cmd == i64::from(pg_layout().cmd_select)
                && !has_rowmarks;
            if mode == SIFT_MODE_RANKED {
                k = joined_limit(root, rel, k, 1.0, cand.semi_rels)?;
            }
            if mode == SIFT_MODE_RANKED && !filter_looked {
                filter = filter_bitmap_path(root, rel)?;
                filter_looked = true;
            }
            let est = scan_est(root, rel, &cand, mode, filter)?;
            if mode == SIFT_MODE_RANKED && late_quals(root, rel, &cand, &est.sc, k0)? {
                let jl = joined_limit(root, rel, k0, est.sc.pass, cand.semi_rels)?;
                if let Some(asked) = planner_late_quals_k(jl, k, est.sc.docs)
                    && asked > 0
                {
                    cand.late_k = asked;
                    cand.late_rows = k0;
                }
            }
            if mode == SIFT_MODE_UNORDERED && any_list_too_long(root, &cand, &est.sc)? {
                continue;
            }
            if let Some(ref kord) = ko {
                let cp = keyed_path(root, rel, &cand, &est, kord, query_limit(root)?)?;
                if !cp.is_null() && cheaper(cp, best_keyed)? {
                    best_keyed = cp;
                }
            }
            if mode == SIFT_MODE_RANKED
                && !est.sc.idx.known
                && g.filter_pushdown != SIFT_PUSHDOWN_FORCE
            {
                unknown_query_path(
                    root,
                    rel,
                    &cand,
                    &est,
                    k,
                    pathkeys,
                    filter,
                    parallel,
                    &mut best,
                    &mut best_partial,
                )?;
            } else {
                if filter.is_null() || g.filter_pushdown != SIFT_PUSHDOWN_FORCE {
                    add_scan_paths(
                        root,
                        rel,
                        &cand,
                        &est,
                        mode,
                        k,
                        pathkeys,
                        filter,
                        false,
                        parallel,
                        only_best,
                        &mut best,
                        &mut best_partial,
                    )?;
                }
                if !filter.is_null() {
                    add_scan_paths(
                        root,
                        rel,
                        &cand,
                        &est,
                        mode,
                        k,
                        pathkeys,
                        filter,
                        true,
                        parallel,
                        only_best,
                        &mut best,
                        &mut best_partial,
                    )?;
                }
            }
        }
    }
    if !best.is_null() && only_best {
        host::replace_paths(rel, best, best_keyed, best_partial)?;
    } else if only_best {
        planner::publish_fallback(root, rel)?;
    }
    Ok(())
}

/* ---- Upper paths (BM25 count & sorted gather pruning) ---- */

fn plain_count(expr: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let ai = node_inspect(expr);
    if ai.tag != NT_AGGREF || !ai.simple_agg {
        return Ok(false);
    }
    if ai.count_all {
        return Ok(true);
    }
    if !ai.count_any || list_len(ai.child.cast()) != 1 {
        return Ok(false);
    }
    let te = node_inspect(list_nth(ai.child.cast(), 0));
    let ce = node_inspect(te.child);
    Ok(ce.tag == NT_CONST && !ce.is_null)
}

fn count_match_groups(
    ii: *mut sift_abi::HostIndexOptInfo,
    group_exprs: *mut sift_abi::PgList,
    target_exprs: *mut sift_abi::PgList,
    cand: &mut ScanCand,
) -> Result<bool, SiftError> {
    cand.ngroup_cols = 0;
    cand.group_exprs = ptr::null_mut();
    let nt_all = list_len(target_exprs);
    if group_exprs.is_null() {
        for i in 0..nt_all {
            if !plain_count(list_nth(target_exprs, i))? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let ng = list_len(group_exprs);
    let mut gcols = Vec::with_capacity(ng);
    let mut gatt = Vec::with_capacity(ng);
    let mut gtype = Vec::with_capacity(ng);
    for i in 0..ng {
        let ge = list_nth(group_exprs, i);
        let (col, ty) = scan_include_col(ii, ge)?;
        gcols.push(col);
        gtype.push(ty);
        let att = if col >= 0 {
            node_inspect(strip_relabel(ge)?).number as i16
        } else {
            0
        };
        gatt.push(att);
    }
    let mut tcols = Vec::with_capacity(nt_all);
    for i in 0..nt_all {
        let e = list_nth(target_exprs, i);
        if plain_count(e)? {
            continue;
        }
        let (col, _) = scan_include_col(ii, e)?;
        tcols.push(col);
    }
    let Some(uniq) = planner_match_groups(&gcols, &tcols) else {
        return Ok(false);
    };
    if uniq.is_empty() {
        return Ok(false);
    }
    for (i, &u) in uniq.iter().enumerate() {
        cand.group_col[i] = gcols[u];
        cand.group_attno[i] = gatt[u];
        cand.group_type[i] = gtype[u];
    }
    cand.ngroup_cols = uniq.len();
    cand.group_exprs = group_exprs;
    Ok(true)
}

pub(crate) fn count_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    stage: i64,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    let g = planner_globals();
    let cat = catalog_oids()?;
    if stage != i64::from(pg_layout().upperrel_group_agg) || !g.enable_scan || cat.am == 0 {
        return Ok(());
    }
    let chk = hook_dispatch::group_keys(root, input_rel.cast(), output_rel.cast())?;
    if !chk.valid {
        return Ok(());
    }
    let (heapoid, group_exprs, target_exprs) = (chk.oid as u32, chk.exprs, chk.targets);
    let idxlist = host::rel_info(input_rel).indexes;
    let ni = list_len(idxlist);
    let mut matched = None;
    for i in 0..ni {
        let ii = list_nth(idxlist, i);
        let Some(mut cand) = split_quals(root, input_rel, ii.cast(), false)? else {
            continue;
        };
        if (cand.residual.is_null() || cand.attr_all)
            && count_match_groups(ii.cast(), group_exprs, target_exprs, &mut cand)?
        {
            matched = Some(cand);
            break;
        }
    }
    let Some(cand) = matched else {
        return Ok(());
    };
    let cp = count_path(root, input_rel, output_rel, &cand, heapoid, 0)?;
    if cp.is_null() {
        return Ok(());
    }
    planner::add_plan(output_rel, cp, false)?;
    if cand.ngroup_cols == 0 {
        add_parallel_count(root, input_rel, output_rel, &cand, heapoid)?;
    }
    Ok(())
}

fn sorted_gather_of_ranked(path: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let pi = node_inspect(path);
    if pi.tag != NT_SORTPATH {
        return Ok(false);
    }
    let gi = node_inspect(pi.child);
    if gi.tag != NT_GATHERPATH {
        return Ok(false);
    }
    let mut sub = gi.child;
    while node_inspect(sub).tag == NT_PROJECTIONPATH {
        sub = node_inspect(sub).child;
    }
    let si = node_inspect(sub);
    if si.tag != NT_CUSTOMPATH || si.kind != 1 || !si.parallel_aware {
        return Ok(false);
    }
    let mode = node_inspect(list_nth(si.detail.cast(), SIFT_PRIV_MODE as usize)).value as i32;
    Ok(mode == SIFT_MODE_RANKED)
}

pub(crate) fn upper_paths_post(
    root: *mut sift_abi::HostPlannerInfo,
    stage: i64,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    if stage == i64::from(pg_layout().upperrel_group_agg) {
        let info = hook_dispatch::inheritance(root, input_rel)?;
        if info.kind == i64::from(pg_layout().relopt_joinrel) {
            carry_join_scores(root, input_rel, info.scored)?;
        } else if info.kind == i64::from(pg_layout().relopt_baserel) && info.inherit {
            carry_parent_scores(root, input_rel)?;
        }
    }
    if stage == UPPERREL_ORDERED {
        let plist = host::rel_paths(output_rel).paths;
        let mut drops = Vec::new();
        let n = list_len(plist);
        for i in 0..n {
            let p = list_nth(plist, i);
            if sorted_gather_of_ranked(p)? {
                drops.push(p);
            }
        }
        let mut cur = plist;
        for p in drops {
            cur = list_delete_ptr(cur, p)?;
        }
        host::set_paths(output_rel, cur);
    }
    Ok(())
}

/* ---- Post-planning plan walk (`bm25_plan_post.c`) ---- */

fn bitmap_serves(
    plan: *mut sift_abi::PgNode,
    match_expr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let cat = catalog_oids()?;
    let pi = node_inspect(plan);
    if pi.tag == NT_BITMAPAND {
        let n = list_len(pi.child.cast());
        for i in 0..n {
            if bitmap_serves(list_nth(pi.child.cast(), i), match_expr)? {
                return Ok(true);
            }
        }
    } else if pi.tag == NT_BITMAPINDEXSCAN {
        let margs = node_inspect(match_expr).child;
        let ma0 = list_nth(margs.cast(), 0);
        let ma1 = list_nth(margs.cast(), 1);
        let ma2 = node_inspect(list_nth(margs.cast(), 2)).value;
        let n = list_len(pi.child.cast());
        for i in 0..n {
            let q = list_nth(pi.child.cast(), i);
            let qi = node_inspect(q);
            if qi.tag == NT_OPEXPR
                && qi.oid as u32 == cat.match_op
                && node_equal(list_nth(qi.child.cast(), 0), ma0.cast())?
                && node_equal(list_nth(qi.child.cast(), 1), ma1.cast())?
            {
                return Ok(planner::serves(pi.oid, ma2)?);
            }
        }
    }
    Ok(false)
}

fn bitmap_recheck(plan: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let pi = node_inspect(plan);
    if pi.tag != NT_BITMAPHEAPSCAN {
        return Ok(());
    }
    let cat = catalog_oids()?;
    let mut served = Vec::new();
    let n = list_len(pi.detail.cast());
    for i in 0..n {
        let q = list_nth(pi.detail.cast(), i);
        let qi = node_inspect(q);
        if qi.tag == NT_FUNCEXPR && qi.oid as u32 == cat.match_idx_func {
            let a3 = node_inspect(list_nth(qi.child.cast(), 2));
            if a3.tag == NT_CONST && bitmap_serves(pi.child, q)? {
                served.push(q);
            }
        }
    }
    for q in served {
        host::move_bitmap_qual(plan, q)?;
    }
    Ok(())
}

fn has_score_column(mt: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let tl = host::modify_targets(mt);
    let n = list_len(tl);
    for i in 0..n {
        let te = node_inspect(list_nth(tl, i));
        if te.tag == NT_TARGETENTRY && te.junk && !te.detail.is_null() {
            let bytes = unsafe { core::ffi::CStr::from_ptr(te.detail.cast()).to_bytes() };
            if post_returning_score_idx(bytes).is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn finish_walk(
    stmt: *mut c_void,
    plan: *mut sift_abi::PgNode,
    scans: bool,
) -> Result<(), SiftError> {
    if plan.is_null() {
        return Ok(());
    }
    bitmap_recheck(plan)?;
    planner::finish_tlist(plan)?;
    let pi = node_inspect(plan);
    if pi.tag == NT_MODIFYTABLE && !pi.lists.is_null() && has_score_column(plan)? {
        hook_dispatch::rewrite_returning(plan)?;
    }
    if scans {
        tie_node(stmt, plan)?;
    }
    let ch = host::children(plan);
    finish_walk(stmt, ch.left, scans)?;
    finish_walk(stmt, ch.right, scans)?;
    match pi.tag {
        NT_APPEND | NT_MERGEAPPEND => {
            let n = list_len(pi.extra);
            for i in 0..n {
                finish_walk(stmt, list_nth(pi.extra, i), scans)?;
            }
        }
        NT_SUBQUERYSCAN => finish_walk(stmt, pi.extra.cast(), scans)?,
        NT_CUSTOMSCAN => {
            let n = list_len(pi.lists);
            for i in 0..n {
                finish_walk(stmt, list_nth(pi.lists, i), scans)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn finish_plan(stmt: *mut c_void, scans: bool) -> Result<(), SiftError> {
    let r = host::statement(stmt)?;
    if !r.installed {
        return Ok(());
    }
    finish_walk(stmt, r.tree, scans)?;
    let n = list_len(r.subplans);
    for i in 0..n {
        finish_walk(stmt, list_nth(r.subplans, i), scans)?;
    }
    Ok(())
}
