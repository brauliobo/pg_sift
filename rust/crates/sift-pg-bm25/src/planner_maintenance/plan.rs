//! BM25 planner hooks (rel pathlist, join pathlist, upper paths, score planner)
//! and post-planning plan walks (migrated from `bm25_plan.c` and `bm25_plan_post.c`).

use core::ffi::c_void;
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_bm25::planner_rules::{
    planner_late_quals_k, planner_match_groups, post_returning_score_idx,
};
use sift_host::SiftError;

use super::plan_ast::{
    NT_AGGREF, NT_APPEND, NT_APPENDPATH, NT_BITMAPAND, NT_BITMAPHEAPSCAN, NT_BITMAPINDEXSCAN,
    NT_CONST, NT_CUSTOMPATH, NT_CUSTOMSCAN, NT_FUNCEXPR, NT_GATHERPATH, NT_MERGEAPPEND,
    NT_MERGEAPPENDPATH, NT_MODIFYTABLE, NT_OPEXPR, NT_PROJECTIONPATH, NT_QUERY, NT_SORTPATH,
    NT_SUBQUERYSCAN, NT_TARGETENTRY, SIFT_MODE_RANKED, SIFT_MODE_UNORDERED, SIFT_PRIV_MODE,
    SIFT_PUSHDOWN_FORCE, bms_is_member, bms_is_singleton, bms_is_subset, catalog_oids, list_append,
    list_concat_unique, list_delete_ptr, list_len, list_nth, node_equal, node_inspect,
    planner_globals, rel_info, root_info, strip_relabel,
};
use super::plan_attr::{filter_bitmap_path, scan_attr_tests, scan_include_col, scan_semi_tests};
use super::plan_match::{
    KeyedOrder, cuts_from_above, is_partition, is_score_expr, joined_limit, keyed_order,
    param_limits, query_limit, reads_score_of, rel_secured, scan_limit, scan_match_clause,
    score_exprs, score_walker_collect, sorted_by_score, tie_node,
};
use super::plan_path::{
    ScanCand, add_parallel_count, add_scan_paths, any_list_too_long, cheaper, count_path,
    keyed_path, late_quals, scan_est, unknown_query_path,
};
use super::{Bm25PgCall, pg_op};

use sift_pg_base::abi::consts::{RELKIND_MATVIEW, RELKIND_RELATION};
const UPPERREL_ORDERED: i64 = 6;

fn split_quals(
    root: *mut c_void,
    rel: *mut c_void,
    ii: *mut c_void,
    ranked: bool,
) -> Result<Option<ScanCand>, SiftError> {
    let cat = catalog_oids()?;
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = ii;
    })?;
    if idx.u[2] as u32 != cat.am || idx.b[0] || (!idx.p[4].is_null() && !idx.b[2]) {
        return Ok(None);
    }
    let mut cand = ScanCand {
        index: ii,
        ..ScanCand::default()
    };
    let br = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?
    .p[1];
    let n = list_len(br)?;
    for i in 0..n {
        let rinfo = list_nth(br, i)?;
        if let Some(q) = scan_match_clause(root, rinfo, ii, ranked)? {
            cand.queries = list_append(cand.queries, q)?;
        } else {
            cand.residual = list_append(cand.residual, rinfo)?;
        }
    }
    if cand.queries.is_null() {
        return Ok(None);
    }
    if idx.i[3] > idx.i[2] {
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

fn score_cutoffs(rel: *mut c_void) -> Result<*mut c_void, SiftError> {
    let ri = rel_info(rel, 0)?;
    let relid = ri.u[0] as u32;
    let mut cuts = ptr::null_mut();
    for i in 0..list_len(ri.p[1])? {
        let rinfo = list_nth(ri.p[1], i)?;
        if reads_score_of(node_inspect(rinfo)?.p[1], relid)? {
            cuts = list_append(cuts, rinfo)?;
        }
    }
    Ok(cuts)
}

fn reads_max_score(relid: u32, scores: *mut c_void) -> Result<bool, SiftError> {
    let n = list_len(scores)?;
    for i in 0..n {
        if is_score_expr(list_nth(scores, i)?, relid)? == Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn bm25_scans_only(mut path: *mut c_void) -> Result<bool, SiftError> {
    loop {
        let pi = node_inspect(path)?;
        if pi.i[1] == NT_PROJECTIONPATH {
            path = pi.p[1];
            continue;
        }
        if pi.i[1] == NT_CUSTOMPATH {
            return Ok(pi.i[2] == 1 || pi.i[2] == 4);
        }
        if pi.i[1] == NT_APPENDPATH || pi.i[1] == NT_MERGEAPPENDPATH {
            let subs = pi.p[1];
            let n = list_len(subs)?;
            if n == 0 {
                return Ok(false);
            }
            for i in 0..n {
                if !bm25_scans_only(list_nth(subs, i)?)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        return Ok(false);
    }
}

fn is_append(path: *mut c_void) -> Result<bool, SiftError> {
    let t = node_inspect(path)?.i[1];
    Ok(t == NT_APPENDPATH || t == NT_MERGEAPPENDPATH)
}

fn carry_scores(path: *mut c_void, scores: *mut c_void) -> Result<(), SiftError> {
    let n = list_len(scores)?;
    for i in 0..n {
        let _ = pg_op(25, 0, |c| {
            c.p[0] = path;
            c.p[1] = list_nth(scores, i).unwrap_or(ptr::null_mut());
        })?;
    }
    Ok(())
}

fn carry_parent_scores(root: *mut c_void, rel: *mut c_void) -> Result<(), SiftError> {
    let scores = score_exprs(root, rel)?;
    let plist = pg_op(21, 0, |c| {
        c.i[1] = 2;
        c.p[0] = rel;
    })?
    .p[1];
    let n = list_len(plist)?;
    for i in 0..n {
        let p = list_nth(plist, i)?;
        if is_append(p)? && bm25_scans_only(p)? {
            carry_scores(p, scores)?;
        }
    }
    Ok(())
}

fn join_scores(
    root: *mut c_void,
    joinrel: *mut c_void,
    scored: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let jrelids = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = joinrel;
    })?
    .p[7];
    let mut scores = ptr::null_mut();
    let n = list_len(scored)?;
    for i in 0..n {
        let r = list_nth(scored, i)?;
        let rid = pg_op(21, 0, |c| {
            c.i[1] = 0;
            c.p[0] = r;
        })?
        .u[0] as i32;
        if bms_is_member(rid, jrelids)? {
            scores = list_concat_unique(scores, score_exprs(root, r)?)?;
        }
    }
    Ok(scores)
}

fn carry_join_scores(
    root: *mut c_void,
    joinrel: *mut c_void,
    scored: *mut c_void,
) -> Result<(), SiftError> {
    let scores = join_scores(root, joinrel, scored)?;
    if scores.is_null() {
        return Ok(());
    }
    let pl = pg_op(21, 0, |c| {
        c.i[1] = 2;
        c.p[0] = joinrel;
    })?;
    for list in [pl.p[1], pl.p[2]] {
        let n = list_len(list)?;
        for i in 0..n {
            let p = list_nth(list, i)?;
            if !is_append(p)? {
                carry_scores(p, scores)?;
            }
        }
    }
    Ok(())
}

fn set_join_pathlist(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: i32,
    extra: *mut c_void,
) -> Result<(), SiftError> {
    let js = pg_op(25, 1, |c| {
        c.p[0] = root;
        c.p[1] = joinrel;
        c.p[2] = outerrel;
        c.p[3] = innerrel;
        c.i[1] = i64::from(jointype);
        c.p[4] = extra;
    })?;
    let scored = js.p[5];
    let no_scores = join_scores(root, joinrel, scored)?.is_null();
    let _ = pg_op(25, 2, |c| {
        c.p[0] = root;
        c.p[1] = joinrel;
        c.p[2] = outerrel;
        c.p[3] = innerrel;
        c.i[1] = i64::from(jointype);
        c.p[4] = extra;
        c.b[0] = no_scores;
        c.b[1] = js.b[0];
        c.p[5] = js.p[6];
    })?;
    let all_baserels = root_info(root)?.p[1];
    let jrelids = rel_info(joinrel, 0)?.p[7];
    if !scored.is_null() && !bms_is_subset(all_baserels, jrelids)? {
        carry_join_scores(root, joinrel, scored)?;
    }
    Ok(())
}

fn set_rel_pathlist(
    root: *mut c_void,
    rel: *mut c_void,
    rti: u32,
    rte: *mut c_void,
) -> Result<(), SiftError> {
    let pre = pg_op(25, 3, |c| {
        c.p[0] = root;
        c.p[1] = rel;
        c.p[2] = rte;
        c.u[0] = u64::from(rti);
    })?;
    let (rtekind, relkind, reloptkind, cmd) = (pre.i[1], pre.i[2], pre.i[3], pre.i[4]);
    let (inh, dummy, has_ret, has_rowmarks) = (pre.b[0], pre.b[1], pre.b[2], pre.b[3]);
    let cat = catalog_oids()?;
    if rtekind != i64::from(pg_layout().rte_relation)
        || pre.u[0] != 0
        || (reloptkind != i64::from(pg_layout().relopt_baserel)
            && reloptkind != i64::from(pg_layout().relopt_other_member_rel))
        || cat.am == 0
    {
        return Ok(());
    }
    if has_ret && cmd == i64::from(pg_layout().cmd_merge) {
        let scores = score_exprs(root, rel)?;
        let found = score_walker_collect(pre.p[3], rti, scores)?;
        if !found.is_null() {
            let _ = pg_op(25, 4, |c| c.i[1] = 0)?;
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
        let _ = pg_op(25, 4, |c| c.i[1] = 1)?;
    }
    let cuts = score_cutoffs(rel)?;
    let pk = sorted_by_score(root, rel)?;
    let ranked = pk.is_some();
    let only_best = ranked || !scores.is_null() || !cuts.is_null();
    if !only_best && !pg_op(25, 5, |c| c.p[0] = root)?.b[0] {
        return Ok(());
    }
    let g = planner_globals()?;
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
        let _ = pg_op(25, 4, |c| {
            c.i[1] = 2;
            c.u[0] = pre.u[1];
        })?;
    }
    let mut filter = ptr::null_mut();
    let mut filter_looked = false;
    let mut best = ptr::null_mut();
    let mut best_partial = ptr::null_mut();
    let mut best_keyed = ptr::null_mut();
    let all_baserels = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .p[1];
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
        let idxlist = pg_op(21, 0, |c| {
            c.i[1] = 0;
            c.p[0] = rel;
        })?
        .p[2];
        let ni = list_len(idxlist)?;
        for i in 0..ni {
            let ii = list_nth(idxlist, i)?;
            let Some(mut cand) = split_quals(root, rel, ii, only_best)? else {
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
        let _ = pg_op(25, 6, |c| {
            c.p[0] = rel;
            c.p[1] = best;
            c.p[2] = best_keyed;
            c.p[3] = best_partial;
        })?;
    } else if only_best {
        let _ = pg_op(25, 7, |c| {
            c.p[0] = root;
            c.p[1] = rel;
        })?;
    }
    Ok(())
}

/* ---- Upper paths (BM25 count & sorted gather pruning) ---- */

fn plain_count(expr: *mut c_void) -> Result<bool, SiftError> {
    let ai = node_inspect(expr)?;
    if ai.i[1] != NT_AGGREF || !ai.b[0] {
        return Ok(false);
    }
    if ai.b[1] {
        return Ok(true);
    }
    if !ai.b[2] || list_len(ai.p[1])? != 1 {
        return Ok(false);
    }
    let te = node_inspect(list_nth(ai.p[1], 0)?)?;
    let ce = node_inspect(te.p[1])?;
    Ok(ce.i[1] == NT_CONST && !ce.b[0])
}

fn count_match_groups(
    ii: *mut c_void,
    group_exprs: *mut c_void,
    target_exprs: *mut c_void,
    cand: &mut ScanCand,
) -> Result<bool, SiftError> {
    cand.ngroup_cols = 0;
    cand.group_exprs = ptr::null_mut();
    let nt_all = list_len(target_exprs)?;
    if group_exprs.is_null() {
        for i in 0..nt_all {
            if !plain_count(list_nth(target_exprs, i)?)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let ng = list_len(group_exprs)?;
    let mut gcols = Vec::with_capacity(ng);
    let mut gatt = Vec::with_capacity(ng);
    let mut gtype = Vec::with_capacity(ng);
    for i in 0..ng {
        let ge = list_nth(group_exprs, i)?;
        let (col, ty) = scan_include_col(ii, ge)?;
        gcols.push(col);
        gtype.push(ty);
        let att = if col >= 0 {
            node_inspect(strip_relabel(ge)?)?.i[3] as i16
        } else {
            0
        };
        gatt.push(att);
    }
    let mut tcols = Vec::with_capacity(nt_all);
    for i in 0..nt_all {
        let e = list_nth(target_exprs, i)?;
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
    root: *mut c_void,
    stage: i64,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) -> Result<(), SiftError> {
    let g = planner_globals()?;
    let cat = catalog_oids()?;
    if stage != i64::from(pg_layout().upperrel_group_agg) || !g.enable_scan || cat.am == 0 {
        return Ok(());
    }
    let chk = pg_op(25, 8, |c| {
        c.p[0] = root;
        c.p[1] = input_rel;
        c.p[2] = output_rel;
    })?;
    if !chk.b[0] {
        return Ok(());
    }
    let (heapoid, group_exprs, target_exprs) = (chk.u[0] as u32, chk.p[3], chk.p[4]);
    let idxlist = rel_info(input_rel, 0)?.p[2];
    let ni = list_len(idxlist)?;
    let mut matched = None;
    for i in 0..ni {
        let ii = list_nth(idxlist, i)?;
        let Some(mut cand) = split_quals(root, input_rel, ii, false)? else {
            continue;
        };
        if (cand.residual.is_null() || cand.attr_all)
            && count_match_groups(ii, group_exprs, target_exprs, &mut cand)?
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
    let _ = pg_op(23, 12, |c| {
        c.p[0] = output_rel;
        c.p[1] = cp;
        c.b[0] = false;
    })?;
    if cand.ngroup_cols == 0 {
        add_parallel_count(root, input_rel, output_rel, &cand, heapoid)?;
    }
    Ok(())
}

fn sorted_gather_of_ranked(path: *mut c_void) -> Result<bool, SiftError> {
    let pi = node_inspect(path)?;
    if pi.i[1] != NT_SORTPATH {
        return Ok(false);
    }
    let gi = node_inspect(pi.p[1])?;
    if gi.i[1] != NT_GATHERPATH {
        return Ok(false);
    }
    let mut sub = gi.p[1];
    while node_inspect(sub)?.i[1] == NT_PROJECTIONPATH {
        sub = node_inspect(sub)?.p[1];
    }
    let si = node_inspect(sub)?;
    if si.i[1] != NT_CUSTOMPATH || si.i[2] != 1 || !si.b[1] {
        return Ok(false);
    }
    let mode = node_inspect(list_nth(si.p[2], SIFT_PRIV_MODE as usize)?)?.u[1] as i32;
    Ok(mode == SIFT_MODE_RANKED)
}

fn upper_paths_post(
    root: *mut c_void,
    stage: i64,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) -> Result<(), SiftError> {
    if stage == i64::from(pg_layout().upperrel_group_agg) {
        let info = pg_op(25, 9, |c| {
            c.p[0] = root;
            c.p[1] = input_rel;
        })?;
        if info.i[1] == i64::from(pg_layout().relopt_joinrel) {
            carry_join_scores(root, input_rel, info.p[2])?;
        } else if info.i[1] == i64::from(pg_layout().relopt_baserel) && info.b[0] {
            carry_parent_scores(root, input_rel)?;
        }
    }
    if stage == UPPERREL_ORDERED {
        let plist = pg_op(21, 0, |c| {
            c.i[1] = 2;
            c.p[0] = output_rel;
        })?
        .p[1];
        let mut drops = Vec::new();
        let n = list_len(plist)?;
        for i in 0..n {
            let p = list_nth(plist, i)?;
            if sorted_gather_of_ranked(p)? {
                drops.push(p);
            }
        }
        let mut cur = plist;
        for p in drops {
            cur = list_delete_ptr(cur, p)?;
        }
        let _ = pg_op(25, 10, |c| {
            c.p[0] = output_rel;
            c.p[1] = cur;
        })?;
    }
    Ok(())
}

/* ---- Post-planning plan walk (`bm25_plan_post.c`) ---- */

fn bitmap_serves(plan: *mut c_void, match_expr: *mut c_void) -> Result<bool, SiftError> {
    let cat = catalog_oids()?;
    let pi = node_inspect(plan)?;
    if pi.i[1] == NT_BITMAPAND {
        let n = list_len(pi.p[1])?;
        for i in 0..n {
            if bitmap_serves(list_nth(pi.p[1], i)?, match_expr)? {
                return Ok(true);
            }
        }
    } else if pi.i[1] == NT_BITMAPINDEXSCAN {
        let margs = node_inspect(match_expr)?.p[1];
        let ma0 = list_nth(margs, 0)?;
        let ma1 = list_nth(margs, 1)?;
        let ma2 = node_inspect(list_nth(margs, 2)?)?.u[1];
        let n = list_len(pi.p[1])?;
        for i in 0..n {
            let q = list_nth(pi.p[1], i)?;
            let qi = node_inspect(q)?;
            if qi.i[1] == NT_OPEXPR
                && qi.u[0] as u32 == cat.match_op
                && node_equal(list_nth(qi.p[1], 0)?, ma0)?
                && node_equal(list_nth(qi.p[1], 1)?, ma1)?
            {
                return Ok(pg_op(22, 2, |c| {
                    c.u[0] = pi.u[0];
                    c.u[1] = ma2;
                })?
                .b[0]);
            }
        }
    }
    Ok(false)
}

fn bitmap_recheck(plan: *mut c_void) -> Result<(), SiftError> {
    let pi = node_inspect(plan)?;
    if pi.i[1] != NT_BITMAPHEAPSCAN {
        return Ok(());
    }
    let cat = catalog_oids()?;
    let mut served = Vec::new();
    let n = list_len(pi.p[2])?;
    for i in 0..n {
        let q = list_nth(pi.p[2], i)?;
        let qi = node_inspect(q)?;
        if qi.i[1] == NT_FUNCEXPR && qi.u[0] as u32 == cat.match_idx_func {
            let a3 = node_inspect(list_nth(qi.p[1], 2)?)?;
            if a3.i[1] == NT_CONST && bitmap_serves(pi.p[1], q)? {
                served.push(q);
            }
        }
    }
    for q in served {
        let _ = pg_op(25, 11, |c| {
            c.p[0] = plan;
            c.p[1] = q;
        })?;
    }
    Ok(())
}

fn has_score_column(mt: *mut c_void) -> Result<bool, SiftError> {
    let tl = pg_op(25, 12, |c| c.p[0] = mt)?.p[1];
    let n = list_len(tl)?;
    for i in 0..n {
        let te = node_inspect(list_nth(tl, i)?)?;
        if te.i[1] == NT_TARGETENTRY && te.b[0] && !te.p[2].is_null() {
            let bytes = unsafe { core::ffi::CStr::from_ptr(te.p[2].cast()).to_bytes() };
            if post_returning_score_idx(bytes).is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn finish_walk(stmt: *mut c_void, plan: *mut c_void, scans: bool) -> Result<(), SiftError> {
    if plan.is_null() {
        return Ok(());
    }
    bitmap_recheck(plan)?;
    let _ = pg_op(25, 13, |c| c.p[0] = plan)?;
    let pi = node_inspect(plan)?;
    if pi.i[1] == NT_MODIFYTABLE && !pi.p[4].is_null() && has_score_column(plan)? {
        let _ = pg_op(25, 14, |c| c.p[0] = plan)?;
    }
    if scans {
        tie_node(stmt, plan)?;
    }
    let ch = pg_op(25, 16, |c| c.p[0] = plan)?;
    finish_walk(stmt, ch.p[1], scans)?;
    finish_walk(stmt, ch.p[5], scans)?;
    match pi.i[1] {
        NT_APPEND | NT_MERGEAPPEND => {
            let n = list_len(pi.p[3])?;
            for i in 0..n {
                finish_walk(stmt, list_nth(pi.p[3], i)?, scans)?;
            }
        }
        NT_SUBQUERYSCAN => finish_walk(stmt, pi.p[3], scans)?,
        NT_CUSTOMSCAN => {
            let n = list_len(pi.p[4])?;
            for i in 0..n {
                finish_walk(stmt, list_nth(pi.p[4], i)?, scans)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn finish_plan(stmt: *mut c_void, scans: bool) -> Result<(), SiftError> {
    let r = pg_op(25, 15, |c| c.p[0] = stmt)?;
    if !r.b[0] {
        return Ok(());
    }
    finish_walk(stmt, r.p[1], scans)?;
    let n = list_len(r.p[2])?;
    for i in 0..n {
        finish_walk(stmt, list_nth(r.p[2], i)?, scans)?;
    }
    Ok(())
}

pub(crate) fn dispatch_entry(id: i32, c: &mut Bm25PgCall) -> Result<(), SiftError> {
    match id {
        70..=72 => super::plan_attr::dispatch_entry(id, c),
        73..=85 => super::plan_match::dispatch_entry(id, c),
        86..=91 => super::plan_path::dispatch_entry(id, c),
        92 => {
            c.b[0] = bm25_scans_only(c.p[0])?;
            Ok(())
        }
        93 => set_rel_pathlist(c.p[0], c.p[1], c.u[0] as u32, c.p[2]),
        94 => set_join_pathlist(c.p[0], c.p[1], c.p[2], c.p[3], c.i[1] as i32, c.p[4]),
        95 => count_upper_paths(c.p[0], c.i[1], c.p[1], c.p[2]),
        96 => upper_paths_post(c.p[0], c.i[1], c.p[1], c.p[2]),
        97 => finish_plan(c.p[0], c.b[0]),
        98 => {
            if c.p[0].is_null() {
                c.i[0] = -1;
            } else {
                let bytes = unsafe { core::ffi::CStr::from_ptr(c.p[0].cast()).to_bytes() };
                c.i[0] = i64::from(post_returning_score_idx(bytes).unwrap_or(-1));
            }
            Ok(())
        }
        _ => Err(SiftError::Invariant {
            msg: format!("unknown plan entry id {id}"),
        }),
    }
}

#[allow(dead_code)]
fn _use_plan_consts() -> i64 {
    NT_QUERY + (core::mem::size_of::<KeyedOrder>() as i64)
}
