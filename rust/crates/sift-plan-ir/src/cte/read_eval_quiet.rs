//! Quiet own-raises and post-aggregate materialized-dep drivers (`src/agg/plan/cte_read_eval.c`).

use std::collections::BTreeSet;

use crate::cte::read_eval::TlistRaiseEntry;
use crate::cte::read_eval::eval_expr_refs_rtis;
use crate::cte::read_eval::eval_tlist_raising;
use crate::cte::read_eval::postagg_mat_dep_eligible;
use crate::cte::read_eval::quiet_own_raises_eligible;
use crate::cte::read_eval_driver::CteReadEvalHost;
use crate::cte::read_eval_driver::append_fence_rtis;
use crate::cte::read_eval_driver::bms_to_set;
use crate::cte::read_eval_driver::run_body_filters;
use crate::pg_ast::{
    PG_JOIN_INNER, PG_JOIN_LEFT, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_RANGE_TBL_REF,
    PG_NODE_VAR, PG_Q_HAS_AGGS, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_HAVING, PG_Q_HAS_SETOPS,
    PG_Q_HAS_SORT, PG_Q_SELECT, PG_RTE_FUNCTION, PG_RTE_JOIN, PG_RTE_LATERAL, PG_RTE_RELATION,
    PG_RTE_SEC_QUALS, PG_RTE_SUBQUERY, PgPtr, PgVarInfo,
};

fn cte_projects_plain_column<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    stack: PgPtr,
    te: PgPtr,
    depth: i32,
) -> Result<bool, H::Error> {
    if depth > 16 || te.is_null() {
        return Ok(false);
    }
    let (resjunk, expr) = host.te_expr_only(te);
    if resjunk || host.node_kind(expr) != PG_NODE_VAR {
        return Ok(false);
    }
    let PgVarInfo {
        varno,
        varattno: attno,
        levelsup,
        ..
    } = host.var_info(expr);
    let rtable = host.query_info(q).rtable;
    if levelsup != 0 || varno < 1 || (varno as usize) > host.list_len(rtable) {
        return Ok(false);
    }
    if host
        .rte_info(host.list_nth(rtable, (varno - 1) as usize))
        .kind
        == PG_RTE_RELATION
    {
        return Ok(true);
    }
    if attno <= 0 {
        return Ok(false);
    }
    let Some((sub, sub_stack)) = host.rte_subquery_step(q, stack, varno)? else {
        return Ok(false);
    };
    let sqi = host.query_info(sub);
    let plain = (sqi.flags & PG_Q_SELECT) != 0
        && (sqi.flags & PG_Q_HAS_SETOPS) == 0
        && cte_projects_plain_column(
            host,
            sub,
            sub_stack,
            host.te_by_resno(sqi.tlist, attno),
            depth + 1,
        )?;
    host.list_free(sub_stack);
    Ok(plain)
}

fn cte_projects_derived<H: CteReadEvalHost>(
    host: &mut H,
    body: PgPtr,
    parents_tf: PgPtr,
) -> Result<bool, H::Error> {
    let mut stack = PgPtr::default();
    for i in 0..host.list_len(parents_tf) {
        stack = host.list_cons(host.list_nth(parents_tf, i), stack)?;
    }
    stack = host.list_cons(body, stack)?;
    let tlist = host.query_info(body).tlist;
    let mut derived = false;
    for i in 0..host.list_len(tlist) {
        let te = host.list_nth(tlist, i);
        let (resjunk, _) = host.te_expr_only(te);
        if !resjunk && !cte_projects_plain_column(host, body, stack, te, 0)? {
            derived = true;
            break;
        }
    }
    host.list_free(stack);
    Ok(derived)
}

fn subq_has_lateral_jsonb_srf<H: CteReadEvalHost>(
    host: &mut H,
    subq: PgPtr,
) -> Result<bool, H::Error> {
    if subq.is_null() {
        return Ok(false);
    }
    let qi = host.query_info(subq);
    if (qi.flags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE)) != 0 {
        return Ok(false);
    }
    for i in 0..host.list_len(qi.rtable) {
        let rptr = host.list_nth(qi.rtable, i);
        let r = host.rte_info(rptr);
        if r.kind == PG_RTE_FUNCTION && (r.flags & PG_RTE_LATERAL) != 0 {
            let fns = host.rte_info(rptr).aux;
            if host.list_len(fns) == 1 && host.rtf_is_jsonb_srf(host.list_nth(fns, 0))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn tree_join_quals_raise<H: CteReadEvalHost>(
    host: &mut H,
    chk: PgPtr,
    n: PgPtr,
) -> Result<bool, H::Error> {
    if n.is_null() {
        return Ok(false);
    }
    let ji = host.join_info(n);
    match ji.kind {
        PG_NODE_JOIN_EXPR => {
            if !ji.quals.is_null() && host.where_qual_raises(chk, ji.quals)? {
                return Ok(true);
            }
            Ok(tree_join_quals_raise(host, chk, ji.a)? || tree_join_quals_raise(host, chk, ji.b)?)
        }
        PG_NODE_FROM_EXPR => {
            for i in 0..host.list_len(ji.a) {
                if tree_join_quals_raise(host, chk, host.list_nth(ji.a, i))? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// Runs `sift_cte_quiet_own_raises_ok`.
#[allow(clippy::too_many_arguments)]
pub fn run_quiet_own_raises_ok<H: CteReadEvalHost>(
    host: &mut H,
    q: PgPtr,
    f: PgPtr,
    uncond: bool,
    where_raises: bool,
    exact_where: bool,
    uncond_reach_rtis: PgPtr,
    all_read_rtis: PgPtr,
    inline_dimension: bool,
    stack: PgPtr,
    parents_tf: PgPtr,
    owner: PgPtr,
    body: PgPtr,
    name: PgPtr,
    safe_queries: PgPtr,
    fence_rtes: &mut PgPtr,
    deferred_fence_rtes: &mut PgPtr,
    where_float_fold: &mut bool,
) -> Result<bool, H::Error> {
    let fq = host.query_info(f);
    let grouped_bounds = host.grouped_bounds_ok(f)?;
    if !quiet_own_raises_eligible(fq.flags, grouped_bounds) {
        return Ok(false);
    }
    let filters = run_body_filters(host, body);
    let check_plain_agg = inline_dimension || cte_projects_derived(host, body, parents_tf)?;
    let fence_raises = check_plain_agg || filters;

    let strip_float = !where_raises || uncond || exact_where;
    let strip_having = strip_float && (!where_raises || (uncond && grouped_bounds));
    let (chk, raw_tlist, raw_having, stripped) = host.prepare_chk_query(
        f,
        stack,
        owner,
        body,
        name,
        strip_float,
        where_raises,
        strip_having,
    )?;
    if strip_float && where_raises {
        *where_float_fold = stripped;
    }

    let mut reach_rtis = bms_to_set(host, all_read_rtis);
    let mut jsonb_rtis = BTreeSet::new();
    let chk_qi = host.query_info(chk);
    if !chk_qi.jointree.is_null() && tree_join_quals_raise(host, chk, chk_qi.jointree)? {
        return Ok(false);
    }

    let f_rtable = fq.rtable;
    let q_rtable = host.query_info(q).rtable;
    let n_f_rtes = host.list_len(f_rtable);
    let n_q_rtes = host.list_len(q_rtable);
    let n_chk_rtes = host.list_len(chk_qi.rtable);

    for idx in 0..n_chk_rtes {
        let rti = (idx + 1) as u32;
        let rte_ptr = host.list_nth(chk_qi.rtable, idx);
        let rte = host.rte_info(rte_ptr);
        if rte.kind == PG_RTE_FUNCTION {
            let fn_raises = host.rte_fn_raises(chk, rte_ptr)?;
            let fns = rte.aux;
            let exact_srf = exact_where
                && host.list_len(fns) == 1
                && host.rtf_is_jsonb_srf(host.list_nth(fns, 0))?;
            if exact_srf {
                reach_rtis.insert(rti);
                jsonb_rtis.insert(rti);
                continue;
            }
            let lat_bad = (rte.flags & PG_RTE_LATERAL) == 0
                || (rte.flags & PG_RTE_SEC_QUALS) != 0
                || (rti as usize) > n_f_rtes;
            if !fn_raises && lat_bad {
                continue;
            }
            let (lat_ok, is_jsonb) = if lat_bad {
                (false, false)
            } else {
                host.lateral_fn_after_body_ok(
                    f,
                    host.list_nth(f_rtable, idx),
                    uncond_reach_rtis,
                    stack,
                    parents_tf,
                    owner,
                    body,
                    name,
                    safe_queries,
                    where_raises && !exact_where,
                )?
            };
            if !lat_ok {
                if fn_raises {
                    return Ok(false);
                }
                continue;
            }
            reach_rtis.insert(rti);
            if is_jsonb {
                jsonb_rtis.insert(rti);
            }
            if fn_raises && fence_raises {
                if is_jsonb {
                    append_fence_rtis(host, q, all_read_rtis, deferred_fence_rtes)?;
                } else {
                    append_fence_rtis(host, q, all_read_rtis, fence_rtes)?;
                }
            }
        } else if host.bms_member(all_read_rtis, rti as i32)
            && idx < n_q_rtes
            && host.rte_info(host.list_nth(q_rtable, idx)).kind == PG_RTE_SUBQUERY
        {
            let qr = host.rte_info(host.list_nth(q_rtable, idx));
            if subq_has_lateral_jsonb_srf(host, qr.subquery)? {
                jsonb_rtis.insert(rti);
            }
        } else if rte.kind == PG_RTE_JOIN
            && (rte.jtype == PG_JOIN_LEFT || rte.jtype == PG_JOIN_INNER)
        {
            if !jsonb_rtis.is_empty() {
                jsonb_rtis.insert(rti);
            }
        } else if host.rte_other_raises(chk, rte_ptr)? {
            return Ok(false);
        }
    }

    if !chk_qi.jointree.is_null() {
        let jt_quals = host.join_info(chk_qi.jointree).quals;
        if !jt_quals.is_null() && host.where_qual_raises(chk, jt_quals)? {
            if where_raises || !uncond || host.bms_empty(uncond_reach_rtis) {
                return Ok(false);
            }
            for c in host.query_conds_implicit(chk)? {
                if host.where_qual_raises(chk, c)? {
                    let (vnos, _, _) = host.pull_expr_varnos(c)?;
                    if !vnos.iter().any(|v| reach_rtis.contains(v)) {
                        return Ok(false);
                    }
                }
            }
            if fence_raises {
                append_fence_rtis(host, q, all_read_rtis, fence_rtes)?;
            }
        }
    }

    if host.sorts_or_having_raises(
        chk,
        raw_having,
        !where_raises && uncond && grouped_bounds,
        where_raises,
    )? {
        return Ok(false);
    }

    if host.tlist_may_raise(chk)? {
        if where_raises && !exact_where {
            return Ok(false);
        }
        let n_tl = host.list_len(chk_qi.tlist);
        if n_tl != host.list_len(fq.tlist) || n_tl != host.list_len(raw_tlist) {
            return Ok(false);
        }
        let single_rel_no_qual = uncond
            && (chk_qi.flags & PG_Q_HAS_AGGS) != 0
            && (chk_qi.flags & PG_Q_HAS_HAVING) == 0
            && !chk_qi.jointree.is_null()
            && {
                let jt = host.join_info(chk_qi.jointree);
                jt.quals.is_null()
                    && host.list_len(jt.a) == 1
                    && host.node_kind(host.list_nth(jt.a, 0)) == PG_NODE_RANGE_TBL_REF
                    && reach_rtis.contains(&(host.join_info(host.list_nth(jt.a, 0)).rti as u32))
            };
        let skip_plain_agg = single_rel_no_qual && !check_plain_agg;
        let mut entries = Vec::with_capacity(n_tl);
        for i in 0..n_tl {
            let (_, te_expr) =
                host.te_kept_and_expr(host.list_nth(chk_qi.tlist, i), true, PgPtr::default());
            let (_, raw_expr) =
                host.te_kept_and_expr(host.list_nth(raw_tlist, i), true, PgPtr::default());
            let (_, orig_expr) =
                host.te_kept_and_expr(host.list_nth(fq.tlist, i), true, PgPtr::default());
            let p =
                host.inspect_tlist_entry(chk, te_expr, raw_expr, orig_expr, skip_plain_agg, false)?;
            let (refs_reach, only_jsonb_ok) = eval_expr_refs_rtis(
                &p.vnos,
                &reach_rtis,
                &jsonb_rtis,
                p.has_planner_replaces,
                p.has_outer_vars,
            );
            entries.push(TlistRaiseEntry {
                expr_may_raise: p.may_raise,
                raw_has_preagg_raise: p.preagg_raise,
                refs_reach,
                only_jsonb_ok,
                orig_has_lvl0_vars: p.orig_has_lvl0_vars,
                orig_bad_sublink: p.orig_bad_sublink,
                stripped_may_raise: p.stripped_may_raise,
            });
        }
        let outcome = eval_tlist_raising(
            &entries,
            (chk_qi.flags & PG_Q_HAS_AGGS) != 0,
            uncond,
            where_raises,
            filters,
            !host.bms_empty(uncond_reach_rtis),
        );
        if !outcome.ok {
            return Ok(false);
        }
        if outcome.need_fence && fence_raises && !exact_where {
            if outcome.only_jsonb {
                append_fence_rtis(host, q, all_read_rtis, deferred_fence_rtes)?;
            } else {
                append_fence_rtis(host, q, all_read_rtis, fence_rtes)?;
            }
        }
    }
    Ok(true)
}

/// Runs `sift_cte_postagg_mat_dep_ok`.
pub fn run_postagg_mat_dep_ok<H: CteReadEvalHost>(
    host: &mut H,
    f: PgPtr,
    stack: PgPtr,
    owner: PgPtr,
    body: PgPtr,
    name: PgPtr,
    where_raises: bool,
) -> Result<bool, H::Error> {
    let fq = host.query_info(f);
    let sorts_r = (fq.flags & PG_Q_HAS_SORT) != 0 && host.sorts_raise(f)?;
    let gb_ok = host.grouped_bounds_ok(f)?;
    if !postagg_mat_dep_eligible(fq.flags, sorts_r, gb_ok) {
        return Ok(false);
    }
    let (chk, raw_tlist, _, _) =
        host.prepare_chk_query(f, stack, owner, body, name, true, where_raises, false)?;
    let chk_tl = host.query_info(chk).tlist;
    let n_tl = host.list_len(chk_tl);
    for i in 0..n_tl {
        let (_, te_expr) = host.te_kept_and_expr(host.list_nth(chk_tl, i), true, PgPtr::default());
        let (_, raw_expr) =
            host.te_kept_and_expr(host.list_nth(raw_tlist, i), true, PgPtr::default());
        let p = host.inspect_tlist_entry(
            chk,
            te_expr,
            raw_expr,
            PgPtr::default(),
            false,
            where_raises,
        )?;
        if p.may_raise && p.preagg_raise {
            return Ok(false);
        }
    }
    Ok(true)
}
