//! BM25 planner hooks (rel pathlist, join pathlist, upper paths, score planner)
//! and post-planning plan walks (migrated from `bm25_plan.c` and `bm25_plan_post.c`).

pub mod ast;
pub mod attr;
pub mod build;
pub mod path;
use super::{hook_dispatch, host, planner_costs};
use crate::planner_maintenance::planner;
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_bm25::planner_rules::{planner_late_quals_k, planner_match_groups, post_returning_score_idx};
use sift_host::SiftError;

use super::plan_match::{
    cuts_from_above, is_partition, is_score_expr, joined_limit, keyed_order, param_limits, query_limit, reads_score_of,
    rel_secured, scan_limit, scan_match_clause, score_exprs, score_walker_collect, sorted_by_score, tie_node,
};
use crate::planner_maintenance::plan::ast::{
    NT_AGGREF, NT_APPEND, NT_APPENDPATH, NT_BITMAPAND, NT_BITMAPHEAPSCAN, NT_BITMAPINDEXSCAN, NT_CONST, NT_CUSTOMPATH,
    NT_CUSTOMSCAN, NT_FUNCEXPR, NT_GATHERPATH, NT_MERGEAPPEND, NT_MERGEAPPENDPATH, NT_MODIFYTABLE, NT_OPEXPR,
    NT_PROJECTIONPATH, NT_SORTPATH, NT_SUBQUERYSCAN, NT_TARGETENTRY, PgRef, PlanIndex, PlanList, PlanNode, PlanRel,
    PlanRoot, PlanSet, PlanStmt, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED, SIFT_PRIV_MODE, SIFT_PUSHDOWN_FORCE,
    bms_is_member, bms_is_singleton, bms_is_subset, catalog_oids, list_append, list_concat_unique, list_delete_ptr,
    list_iter, list_len, list_pair, list_ptr_at, node_equal, node_inspect, opt_node_ptr, planner_globals, root_info,
    strip_relabel,
};
use crate::planner_maintenance::plan::attr::{filter_bitmap_path, scan_attr_tests, scan_include_col, scan_semi_tests};
use crate::planner_maintenance::plan::path::{
    ScanCand, add_parallel_count, add_scan_paths, any_list_too_long, cheaper, count_path, keyed_path, late_quals,
    scan_est, unknown_query_path,
};

use sift_pg_base::abi::consts::{RELKIND_MATVIEW, RELKIND_RELATION};
const UPPERREL_ORDERED: i64 = 6;

fn split_quals<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    ii: PlanIndex<'a>,
    ranked: bool,
) -> Result<Option<ScanCand<'a>>, SiftError> {
    let (root_p, rel_p, ii_p) = (root.as_ptr().cast(), rel.as_ptr().cast(), ii.as_ptr().cast());
    let cat = catalog_oids()?;
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii_p);
    if idx.am as u32 != cat.am || idx.hypothetical || (!idx.predicate.is_null() && !idx.pred_ok) {
        return Ok(None);
    }
    let mut cand = ScanCand::new(ii);
    let (mut queries, mut residual) = (ptr::null_mut(), ptr::null_mut());
    for rinfo in list_iter(host::rel_info(rel_p).restricts) {
        if let Some(q) = scan_match_clause(root_p, rinfo, ii_p, ranked)? {
            queries = list_append(queries, q)?;
        } else {
            residual = list_append(residual, rinfo)?;
        }
    }
    if queries.is_null() {
        return Ok(None);
    }
    // SAFETY: `queries` and `residual` are live lists built in the planner context.
    unsafe {
        cand.queries = PlanList::from_raw(queries.cast());
        cand.residual = PlanList::from_raw(residual.cast());
    }
    if idx.columns > idx.nkeys {
        let (attr, params, asel, aall) = scan_attr_tests(root_p, rel_p, ii_p, residual)?;
        // SAFETY: `attr` and `params` are NIL or live lists built in the planner context.
        unsafe {
            cand.attr = PlanList::from_raw(attr.cast());
            cand.attr_params = PlanList::from_raw(params.cast());
        }
        cand.attr_sel = asel;
        cand.attr_all = aall;
        if ranked {
            let (semi, srels, ssel) = scan_semi_tests(root_p, rel_p, ii_p)?;
            // SAFETY: `semi` and `srels` are NIL/null or live planner objects.
            unsafe {
                cand.semi = PlanList::from_raw(semi.cast());
                cand.semi_rels = PlanSet::from_raw(srels.cast());
            }
            cand.attr_sel *= ssel;
        }
    }
    Ok(Some(cand))
}

fn score_cutoffs<'a>(rel: PlanRel<'a>) -> Result<PlanList<'a>, SiftError> {
    let ri = host::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    let mut cuts = ptr::null_mut();
    for rinfo in list_iter(ri.restricts) {
        if reads_score_of(node_inspect(rinfo).child, relid)? {
            cuts = list_append(cuts, rinfo)?;
        }
    }
    // SAFETY: `cuts` is NIL or a live list built in the planner context.
    Ok(unsafe { PlanList::from_raw(cuts.cast()) })
}

fn reads_max_score(relid: u32, scores: PlanList<'_>) -> Result<bool, SiftError> {
    for s in list_iter(scores.as_ptr().cast()) {
        if is_score_expr(s, relid)? == Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn bm25_scans_only(mut path: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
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
            if list_len(subs.cast()) == 0 {
                return Ok(false);
            }
            for sub in list_iter(subs.cast()) {
                if !bm25_scans_only(sub)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        return Ok(false);
    }
}

fn is_append(path: PlanNode<'_>) -> Result<bool, SiftError> {
    let t = node_inspect(path.as_ptr().cast()).tag;
    Ok(t == NT_APPENDPATH || t == NT_MERGEAPPENDPATH)
}

fn carry_scores(path: PlanNode<'_>, scores: PlanList<'_>) -> Result<(), SiftError> {
    for s in list_iter(scores.as_ptr().cast()) {
        hook_dispatch::add_target(path.as_ptr().cast(), s)?;
    }
    Ok(())
}

fn carry_parent_scores(root: PlanRoot<'_>, rel: PlanRel<'_>) -> Result<(), SiftError> {
    // SAFETY: `score_exprs` returns a live list in the planner context.
    let scores = unsafe { PlanList::from_raw(score_exprs(root.as_ptr().cast(), rel.as_ptr().cast())?.cast()) };
    for p in list_iter(host::rel_paths(rel.as_ptr().cast()).paths) {
        // SAFETY: every path in `rel_paths` is a live `Path` node.
        if let Some(p_ref) = unsafe { PlanNode::from_raw(p.cast()) }
            && is_append(p_ref)?
            && bm25_scans_only(p)?
        {
            carry_scores(p_ref, scores)?;
        }
    }
    Ok(())
}

fn join_scores<'a>(root: PlanRoot<'a>, joinrel: PlanRel<'a>, scored: PlanList<'a>) -> Result<PlanList<'a>, SiftError> {
    let jrelids = host::rel_info(joinrel.as_ptr().cast()).relids;
    let mut scores = ptr::null_mut();
    for r in list_iter(scored.as_ptr().cast()) {
        let rid = host::rel_info(r.cast()).relid as i32;
        if bms_is_member(rid, jrelids)? {
            scores = list_concat_unique(scores, score_exprs(root.as_ptr().cast(), r.cast())?)?;
        }
    }
    // SAFETY: `scores` is NIL or a live list in the planner context.
    Ok(unsafe { PlanList::from_raw(scores.cast()) })
}

fn carry_join_scores<'a>(root: PlanRoot<'a>, joinrel: PlanRel<'a>, scored: PlanList<'a>) -> Result<(), SiftError> {
    let scores = join_scores(root, joinrel, scored)?;
    if scores.is_empty() {
        return Ok(());
    }
    let pl = host::rel_paths(joinrel.as_ptr().cast());
    for list in [pl.paths, pl.partial] {
        for p in list_iter(list) {
            // SAFETY: every path in `joinrel` is a live `Path` node.
            if let Some(p_ref) = unsafe { PlanNode::from_raw(p.cast()) }
                && !is_append(p_ref)?
            {
                carry_scores(p_ref, scores)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn set_join_pathlist<'a>(
    root: PlanRoot<'a>,
    joinrel: PlanRel<'a>,
    outerrel: PlanRel<'a>,
    innerrel: PlanRel<'a>,
    jointype: i32,
    extra: Option<PgRef<'a, sift_pg_sys::pg::JoinPathExtraData>>,
) -> Result<(), SiftError> {
    let (root_p, join_p): (*mut sift_abi::HostPlannerInfo, *mut sift_abi::HostRelOptInfo) =
        (root.as_ptr().cast(), joinrel.as_ptr().cast());
    let js = hook_dispatch::join_sources(root_p)?;
    // SAFETY: `js.scored` is NIL or a live list in the planner context.
    let scored = unsafe { PlanList::from_raw(js.scored.cast()) };
    let no_scores = if scored.is_empty() { true } else { join_scores(root, joinrel, scored)?.is_empty() };
    planner_costs::join_agg_paths(
        root_p,
        join_p.cast(),
        outerrel.as_ptr().cast(),
        innerrel.as_ptr().cast(),
        extra.map_or(ptr::null_mut(), |e| e.as_ptr().cast()),
        js.op_rels,
        i64::from(jointype),
        no_scores,
        js.aggregate,
    )?;
    let all_baserels = root_info(root_p).baserels;
    let jrelids = host::rel_info(join_p).relids;
    if !scored.is_empty() && !bms_is_subset(all_baserels, jrelids)? {
        carry_join_scores(root, joinrel, scored)?;
    }
    Ok(())
}

pub(crate) fn set_rel_pathlist<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    rti: u32,
    rte: PlanNode<'a>,
) -> Result<(), SiftError> {
    let (root_p, rel_p): (*mut sift_abi::HostPlannerInfo, *mut sift_abi::HostRelOptInfo) =
        (root.as_ptr().cast(), rel.as_ptr().cast());
    let pre = planner_costs::rel_agg_paths(root_p, rel_p.cast(), rte.as_ptr().cast(), u64::from(rti))?;
    let (rtekind, relkind, reloptkind, cmd) = (pre.rtekind, pre.relkind, pre.kind, pre.command);
    let (inh, dummy, has_ret, has_rowmarks) = (pre.inherit, pre.dummy, pre.has_returning, pre.rowmarks);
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
        let scores = score_exprs(root_p, rel_p)?;
        let found = score_walker_collect(pre.returning, rti, scores)?;
        if !found.is_null() {
            return Err(planner::score_in_merge_returning());
        }
    }
    if inh {
        carry_parent_scores(root, rel)?;
        return Ok(());
    }
    if (relkind != i64::from(RELKIND_RELATION) && relkind != i64::from(RELKIND_MATVIEW)) || dummy {
        return Ok(());
    }
    // SAFETY: `score_exprs` returns NIL or a live list in the planner context.
    let scores = unsafe { PlanList::from_raw(score_exprs(root_p, rel_p)?.cast()) };
    if is_partition(rel_p)? && reads_max_score(rti, scores)? {
        return Err(planner::best_score_of_partitions());
    }
    let cuts = score_cutoffs(rel)?;
    let pk = sorted_by_score(root_p, rel_p)?;
    let ranked = pk.is_some();
    let only_best = ranked || !scores.is_empty() || !cuts.is_empty();
    if !only_best && !planner::touches_sift(root_p)? {
        return Ok(());
    }
    let g = planner_globals();
    let ko = if only_best
        && !ranked
        && cuts.is_empty()
        && !is_partition(rel_p)?
        && !reads_max_score(rti, scores)?
        && (query_limit(root_p)? > 0 || !param_limits(root_p)?.is_null())
        && !rel_secured(root_p, rel_p)?
    {
        keyed_order(root_p, rel_p)?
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
    if g.rls_scores && reads_max_score(rti, scores)? && rel_secured(root_p, rel_p)? {
        return Err(planner::best_score_with_hidden_rows(pre.oid as u32)?);
    }
    let mut filter: Option<PlanNode<'a>> = None;
    let mut filter_looked = false;
    let mut best: Option<PlanNode<'a>> = None;
    let mut best_partial: Option<PlanNode<'a>> = None;
    let mut best_keyed: Option<PlanNode<'a>> = None;
    let all_baserels = crate::planner_maintenance::plan::ast::root_info(root_p).baserels;
    let single_rel = bms_is_singleton(all_baserels)?;
    let mode = if only_best { SIFT_MODE_RANKED } else { SIFT_MODE_UNORDERED };
    let pathkeys_raw = match pk {
        Some(p) => list_append(ptr::null_mut(), p)?,
        None => ptr::null_mut(),
    };
    // SAFETY: `pathkeys_raw` is NIL or a live list in the planner context.
    let pathkeys = unsafe { PlanList::from_raw(pathkeys_raw.cast()) };
    if g.enable_scan {
        for ii in list_iter(host::rel_info(rel_p).indexes) {
            // SAFETY: every entry in `rel.indexlist` is a live `IndexOptInfo`.
            let Some(ii_ref) = (unsafe { PlanIndex::from_raw(ii.cast()) }) else {
                continue;
            };
            let Some(mut cand) = split_quals(root, rel, ii_ref, only_best)? else {
                continue;
            };
            let k0 = if cuts_from_above(cuts.as_ptr().cast(), rti)? { 0 } else { scan_limit(root_p, ranked)? };
            let mut k = k0;
            let parallel = (mode == SIFT_MODE_UNORDERED || (ranked && k > 0 && single_rel))
                && cmd == i64::from(pg_layout().cmd_select)
                && !has_rowmarks;
            if mode == SIFT_MODE_RANKED {
                k = joined_limit(root_p, rel_p, k, 1.0, cand.semi_rels.as_ptr().cast())?;
            }
            if mode == SIFT_MODE_RANKED && !filter_looked {
                // SAFETY: `filter_bitmap_path` returns null or a live `Path` node.
                filter = unsafe { PlanNode::from_raw(filter_bitmap_path(root_p, rel_p)?.cast()) };
                filter_looked = true;
            }
            let est = scan_est(root, rel, &cand, mode, filter)?;
            if mode == SIFT_MODE_RANKED && late_quals(root, rel, &cand, &est.sc, k0)? {
                let jl = joined_limit(root_p, rel_p, k0, est.sc.pass, cand.semi_rels.as_ptr().cast())?;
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
                if let Some(cp) = keyed_path(root, rel, &cand, &est, kord, query_limit(root_p)?)?
                    && cheaper(cp, best_keyed)?
                {
                    best_keyed = Some(cp);
                }
            }
            let paths = path::ScanPaths { root, rel, cand: &cand, mode, k, pathkeys, filter, parallel, only_best };
            if mode == SIFT_MODE_RANKED && !est.sc.idx.known && g.filter_pushdown != SIFT_PUSHDOWN_FORCE {
                unknown_query_path(&paths, &est, &mut best, &mut best_partial)?;
                continue;
            }
            if filter.is_none() || g.filter_pushdown != SIFT_PUSHDOWN_FORCE {
                add_scan_paths(&paths, &est, false, &mut best, &mut best_partial)?;
            }
            if filter.is_some() {
                add_scan_paths(&paths, &est, true, &mut best, &mut best_partial)?;
            }
        }
    }
    if let Some(best_p) = best
        && only_best
    {
        host::replace_paths(rel_p, best_p.as_ptr().cast(), opt_node_ptr(best_keyed), opt_node_ptr(best_partial))?;
    } else if only_best {
        planner::publish_fallback(root_p, rel_p)?;
    }
    Ok(())
}

/* ---- Upper paths (BM25 count & sorted gather pruning) ---- */

fn plain_count(expr: PlanNode<'_>) -> Result<bool, SiftError> {
    let ai = node_inspect(expr.as_ptr().cast());
    if ai.tag != NT_AGGREF || !ai.simple_agg {
        return Ok(false);
    }
    if ai.count_all {
        return Ok(true);
    }
    if !ai.count_any || list_len(ai.child.cast()) != 1 {
        return Ok(false);
    }
    let te = node_inspect(list_ptr_at(ai.child.cast(), 0));
    let ce = node_inspect(te.child);
    Ok(ce.tag == NT_CONST && !ce.is_null)
}

fn count_match_groups<'a>(
    ii: PlanIndex<'a>,
    group_exprs: PlanList<'a>,
    target_exprs: PlanList<'a>,
    cand: &mut ScanCand<'a>,
) -> Result<bool, SiftError> {
    cand.ngroup_cols = 0;
    cand.group_exprs = PlanList::NIL;
    let nt_all = target_exprs.len();
    if group_exprs.is_empty() {
        for e in list_iter(target_exprs.as_ptr().cast()) {
            // SAFETY: each element of `target_exprs` is a live expression node.
            let Some(e_ref) = (unsafe { PlanNode::from_raw(e.cast()) }) else {
                return Ok(false);
            };
            if !plain_count(e_ref)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let ng = group_exprs.len();
    let mut gcols = Vec::with_capacity(ng);
    let mut gatt = Vec::with_capacity(ng);
    let mut gtype = Vec::with_capacity(ng);
    for ge in list_iter(group_exprs.as_ptr().cast()) {
        let (col, ty) = scan_include_col(ii.as_ptr().cast(), ge)?;
        gcols.push(col);
        gtype.push(ty);
        let att = if col >= 0 { node_inspect(strip_relabel(ge)?).number as i16 } else { 0 };
        gatt.push(att);
    }
    let mut tcols = Vec::with_capacity(nt_all);
    for e in list_iter(target_exprs.as_ptr().cast()) {
        // SAFETY: each element of `target_exprs` is a live expression node.
        if let Some(e_ref) = unsafe { PlanNode::from_raw(e.cast()) }
            && plain_count(e_ref)?
        {
            continue;
        }
        let (col, _) = scan_include_col(ii.as_ptr().cast(), e)?;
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

pub(crate) fn count_upper_paths<'a>(
    root: PlanRoot<'a>,
    stage: i64,
    input_rel: PlanRel<'a>,
    output_rel: PlanRel<'a>,
) -> Result<(), SiftError> {
    let g = planner_globals();
    let cat = catalog_oids()?;
    if stage != i64::from(pg_layout().upperrel_group_agg) || !g.enable_scan || cat.am == 0 {
        return Ok(());
    }
    let chk = hook_dispatch::group_keys(root.as_ptr().cast(), input_rel.as_ptr().cast(), output_rel.as_ptr().cast())?;
    if !chk.valid {
        return Ok(());
    }
    // SAFETY: `chk.exprs` and `chk.targets` are NIL or live lists in the planner context.
    let (heapoid, group_exprs, target_exprs) =
        unsafe { (chk.oid as u32, PlanList::from_raw(chk.exprs.cast()), PlanList::from_raw(chk.targets.cast())) };
    let mut matched = None;
    for ii in list_iter(host::rel_info(input_rel.as_ptr().cast()).indexes) {
        // SAFETY: every entry in `indexlist` is a live `IndexOptInfo`.
        let Some(ii_ref) = (unsafe { PlanIndex::from_raw(ii.cast()) }) else {
            continue;
        };
        let Some(mut cand) = split_quals(root, input_rel, ii_ref, false)? else {
            continue;
        };
        if (cand.residual.is_empty() || cand.attr_all)
            && count_match_groups(ii_ref, group_exprs, target_exprs, &mut cand)?
        {
            matched = Some(cand);
            break;
        }
    }
    let Some(cand) = matched else {
        return Ok(());
    };
    let Some(cp) = count_path(root, input_rel, output_rel, &cand, heapoid, 0)? else {
        return Ok(());
    };
    planner::add_plan(output_rel.as_ptr().cast(), cp.as_ptr().cast(), false)?;
    if cand.ngroup_cols == 0 {
        add_parallel_count(root, input_rel, output_rel, &cand, heapoid)?;
    }
    Ok(())
}

fn sorted_gather_of_ranked(path: PlanNode<'_>) -> Result<bool, SiftError> {
    let pi = node_inspect(path.as_ptr().cast());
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
    let mode = node_inspect(list_ptr_at(si.detail.cast(), SIFT_PRIV_MODE as usize)).value as i32;
    Ok(mode == SIFT_MODE_RANKED)
}

pub(crate) fn upper_paths_post<'a>(
    root: PlanRoot<'a>,
    stage: i64,
    input_rel: PlanRel<'a>,
    output_rel: PlanRel<'a>,
) -> Result<(), SiftError> {
    if stage == i64::from(pg_layout().upperrel_group_agg) {
        let info = hook_dispatch::inheritance(root.as_ptr().cast(), input_rel.as_ptr().cast())?;
        if info.kind == i64::from(pg_layout().relopt_joinrel) {
            // SAFETY: `info.scored` is NIL or a live list in the planner context.
            carry_join_scores(root, input_rel, unsafe { PlanList::from_raw(info.scored.cast()) })?;
        } else if info.kind == i64::from(pg_layout().relopt_baserel) && info.inherit {
            carry_parent_scores(root, input_rel)?;
        }
    }
    if stage == UPPERREL_ORDERED {
        let plist = host::rel_paths(output_rel.as_ptr().cast()).paths;
        let mut drops = Vec::new();
        for p in list_iter(plist) {
            // SAFETY: every element of `plist` is a live `Path` node.
            if let Some(p_ref) = unsafe { PlanNode::from_raw(p.cast()) }
                && sorted_gather_of_ranked(p_ref)?
            {
                drops.push(p);
            }
        }
        let mut cur = plist;
        for p in drops {
            cur = list_delete_ptr(cur, p)?;
        }
        host::set_paths(output_rel.as_ptr().cast(), cur);
    }
    Ok(())
}

/* ---- Post-planning plan walk (`bm25_plan_post.c`) ---- */

fn bitmap_serves(plan: PlanNode<'_>, match_expr: PlanNode<'_>) -> Result<bool, SiftError> {
    let cat = catalog_oids()?;
    let pi = node_inspect(plan.as_ptr().cast());
    if pi.tag == NT_BITMAPAND {
        for child in list_iter(pi.child.cast()) {
            // SAFETY: each child of `BitmapAnd` is a live plan node.
            if let Some(child_ref) = unsafe { PlanNode::from_raw(child.cast()) }
                && bitmap_serves(child_ref, match_expr)?
            {
                return Ok(true);
            }
        }
    } else if pi.tag == NT_BITMAPINDEXSCAN {
        let mut it = list_iter(node_inspect(match_expr.as_ptr().cast()).child.cast());
        let ma0 = it.next().unwrap_or(ptr::null_mut());
        let ma1 = it.next().unwrap_or(ptr::null_mut());
        let ma2 = node_inspect(it.next().unwrap_or(ptr::null_mut())).value;
        for q in list_iter(pi.child.cast()) {
            let qi = node_inspect(q);
            if qi.tag == NT_OPEXPR && qi.oid as u32 == cat.match_op {
                let (q0, q1) = list_pair(qi.child.cast());
                if node_equal(q0, ma0.cast())? && node_equal(q1, ma1.cast())? {
                    return Ok(planner::serves(pi.oid, ma2)?);
                }
            }
        }
    }
    Ok(false)
}

fn bitmap_recheck(plan: PlanNode<'_>) -> Result<(), SiftError> {
    let pi = node_inspect(plan.as_ptr().cast());
    if pi.tag != NT_BITMAPHEAPSCAN {
        return Ok(());
    }
    let cat = catalog_oids()?;
    let mut served = Vec::new();
    for q in list_iter(pi.detail.cast()) {
        let qi = node_inspect(q);
        if qi.tag == NT_FUNCEXPR && qi.oid as u32 == cat.match_idx_func {
            let a3 = node_inspect(list_ptr_at(qi.child.cast(), 2));
            // SAFETY: `pi.child` and `q` are live plan/expression nodes.
            if a3.tag == NT_CONST
                && let (Some(child_ref), Some(q_ref)) =
                    unsafe { (PlanNode::from_raw(pi.child.cast()), PlanNode::from_raw(q.cast())) }
                && bitmap_serves(child_ref, q_ref)?
            {
                served.push(q);
            }
        }
    }
    for q in served {
        host::move_bitmap_qual(plan.as_ptr().cast(), q)?;
    }
    Ok(())
}

fn has_score_column(mt: PlanNode<'_>) -> Result<bool, SiftError> {
    for node in list_iter(host::modify_targets(mt.as_ptr().cast())) {
        let te = node_inspect(node);
        if te.tag == NT_TARGETENTRY && te.junk && !te.detail.is_null() {
            // SAFETY: `TargetEntry.resname` is a NUL-terminated C string when non-null.
            let bytes = unsafe { sift_pg_base::guard::opt_cstr_bytes(te.detail.cast()) };
            if post_returning_score_idx(bytes).is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn finish_walk(stmt: PlanStmt<'_>, plan: Option<PlanNode<'_>>, scans: bool) -> Result<(), SiftError> {
    let Some(plan) = plan else {
        return Ok(());
    };
    bitmap_recheck(plan)?;
    planner::finish_tlist(plan.as_ptr().cast())?;
    let pi = node_inspect(plan.as_ptr().cast());
    if pi.tag == NT_MODIFYTABLE && !pi.lists.is_null() && has_score_column(plan)? {
        hook_dispatch::rewrite_returning(plan.as_ptr().cast())?;
    }
    if scans {
        tie_node(stmt.as_ptr(), plan.as_ptr().cast())?;
    }
    let ch = host::children(plan.as_ptr().cast());
    // SAFETY: child plan nodes belong to the live `PlannedStmt`.
    unsafe {
        finish_walk(stmt, PlanNode::from_raw(ch.left.cast()), scans)?;
        finish_walk(stmt, PlanNode::from_raw(ch.right.cast()), scans)?;
        match pi.tag {
            NT_APPEND | NT_MERGEAPPEND => {
                for sub in list_iter(pi.extra) {
                    finish_walk(stmt, PlanNode::from_raw(sub.cast()), scans)?;
                }
            }
            NT_SUBQUERYSCAN => finish_walk(stmt, PlanNode::from_raw(pi.extra.cast()), scans)?,
            NT_CUSTOMSCAN => {
                for sub in list_iter(pi.lists) {
                    finish_walk(stmt, PlanNode::from_raw(sub.cast()), scans)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn finish_plan(stmt: PlanStmt<'_>, scans: bool) -> Result<(), SiftError> {
    let r = host::statement(stmt.as_ptr().cast())?;
    if !r.installed {
        return Ok(());
    }
    // SAFETY: `r.tree` and `r.subplans` belong to the live `PlannedStmt`.
    unsafe {
        finish_walk(stmt, PlanNode::from_raw(r.tree.cast()), scans)?;
        for sp in list_iter(r.subplans) {
            finish_walk(stmt, PlanNode::from_raw(sp.cast()), scans)?;
        }
    }
    Ok(())
}
