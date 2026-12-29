use super::backend::query;
use super::cte::{
    CteTrial, PlannerParams, alt_agg_ok, alternative_order_ok, cte_inline_ctes_rs,
    cte_plan_plain_in_rs, plan_in_cx, plan_postgres_rs, plan_with_fences, prepare_fences,
    stmt_total_cost, trial_discard, trial_refresh, trial_reset_arms,
};
use super::read_plan::{plan_no_costlier_plain_rs, plan_no_costlier_rs};
use super::refuse::arms_save_rs;
use super::rules_cte::cte_rewrite_rs;
use super::{PB_TAG_QUERY as TAG_QUERY, PB_TAG_RTE as TAG_RTE, backend};
use super::{
    list_len, list_nth, node_tag, pg_copy_object, pg_equal, pg_mcxt_delete, pg_mcxt_switch,
    pg_query_walk,
};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_planner::cte_lateral_beats;
const CTE_COST_FUZZ: f64 = 1.01;
const CTE_PROPAGATE_SINGLE: u32 = 1 << 0;
const CTE_PROPAGATE_SCOPE: u32 = 1 << 1;
use crate::plan::consts::{
    CMD_SELECT, QTW_EXAMINE_RTES_BEFORE, RTE_RELATION_WORD as RTE_RELATION,
    RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};
fn stmt_has_dominated_sift_agg(stmt: *const PgNode) -> Result<bool, SiftError> {
    if stmt.is_null() {
        return Ok(false);
    }
    let mut found = false;
    crate::plan::cte::tree::stmt_walk(stmt.cast_mut(), &mut |p, _| {
        if node_tag(p) == super::PB_TAG_CUSTOM_SCAN {
            if super::misc_plan::plan_arm_rs(p) == 3 {
                found = true;
                return Ok(crate::plan::cte::tree::PlanWalkAct::Stop);
            }
            if super::misc_plan::has_agg_spec_rs(p) {
                let da = backend::sift_range::derived_sources(p)?;
                if da.preagg != 0 || da.list_preagg != 0 || da.summary != 0 {
                    found = true;
                    return Ok(crate::plan::cte::tree::PlanWalkAct::Stop);
                }
            }
        }
        Ok(crate::plan::cte::tree::PlanWalkAct::Continue)
    })?;
    Ok(found)
}
fn plan_adaptive_alt(
    pp: PlannerParams,
    w: *mut PgNode,
    mark_dimensions: bool,
    cx: *mut sift_abi::HostMemCtx,
    caller: *mut sift_abi::HostMemCtx,
    plain: *const PgNode,
    rewritten: *const sift_abi::handles::PlannedStmt,
) -> Result<*mut PgNode, SiftError> {
    let mut aw_a = backend::cte_gsets::cte_dependencies::NewWalk { walk: w };
    aw_a.execute()?;
    let aw = aw_a.walk;
    let mut acx = ptr::null_mut();
    let alt_snap = super::cte::cte_prepare_variant_rs(
        pp.parse,
        caller,
        c"sift adaptive alt snap".as_ptr().cast(),
        true,
        mark_dimensions,
        aw,
        &raw mut acx,
    )?;
    let mut wi = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::WalkFlags; walk: aw);
    wi.execute()?;
    let _ = cte_rewrite_rs(
        alt_snap,
        wi.fences as i32,
        wi.skipped as i32,
        (wi.flags & 1) != 0,
    )?;
    let _ = pg_mcxt_switch(caller)?;
    let mut a = backend::cte_gsets::cte_dependencies::CopyValues::default();
    a.query = pp.parse;
    a.query_string = pp.query_string.cast_mut();
    a.params = pp.bound_params;
    a.context = alt_snap.cast();
    a.plan = cx.cast();
    a.alternative = caller.cast();
    a.stats = plain.cast_mut();
    a.extra = rewritten.cast_mut().cast();
    a.explain_state = pp.explain_state.cast();
    a.cursor_options = pp.cursor_options as i64;
    let res = a.execute();
    let _ = pg_mcxt_delete(acx);
    res?;
    Ok(a.query)
}
pub(super) fn plan_cte_alt_rs(
    pp: PlannerParams,
    alt_orig: *mut PgNode,
    w: *mut PgNode,
    caller: *mut sift_abi::HostMemCtx,
    cx: *mut sift_abi::HostMemCtx,
    plain_out: *mut *mut PgNode,
    plain_cx: *mut *mut sift_abi::HostMemCtx,
    best_cx: *mut *mut sift_abi::HostMemCtx,
    postgres: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let _ = pg_mcxt_switch(cx)?;
    let (alt, fences) = prepare_fences(alt_orig, w)?;
    let mut plain = unsafe { *plain_out };
    let mut trial = sift_pg_base::req!(CteTrial; cx);
    let mut wi = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::WalkFlags; walk: w);
    wi.execute()?;
    let union_collapsed = (wi.flags & 1) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let bounded_u = (wi.flags & 8) != 0;
    let mat_agg = (wi.flags & 16) != 0;
    let raising_empty = (wi.flags & 32) != 0;
    let found = wi.fences as i32;
    let scope_keys = wi.skipped as i32;
    let hoisted = wi.hits as i32;
    let pruned_only_cand = postgres.is_null()
        && found == 0
        && !union_collapsed
        && unsafe { crate::plan::cte::exports::sift_cte_prune_materialized_outputs(alt) };
    let mut rewrites = cte_rewrite_rs(alt, found, scope_keys, union_collapsed)?;
    let only_pruned =
        pruned_only_cand && !rewrites.0 && !rewrites.1 && !rewrites.2 && !rewrites.3 && !rewrites.4;
    let changed = only_pruned || ((rewrites.0 || rewrites.1) && !pg_equal(alt, pp.parse)?);
    let gf = query::guc_flags();
    let agg_force = (gf.flags & (1 << 4)) != 0;
    let enable_hj = (gf.flags & (1 << 9)) != 0;
    let forced = agg_force && (!union_collapsed || bounded_u);
    if postgres.is_null() && (only_pruned || (!rewrites.1 && rewrites.0 && changed)) {
        plan_with_fences(
            PlannerParams { parse: alt, ..pp },
            alt_orig,
            fences,
            w,
            &mut rewrites,
            &mut trial,
            caller,
            0.0,
            true,
        )?;
        if trial.has_agg {
            unsafe { *best_cx = trial.cx };
            return Ok(trial.stmt.cast());
        }
        trial_discard(&mut trial, None, 0, 0.0)?;
        unsafe { *best_cx = ptr::null_mut() };
        if plain.is_null() {
            plain = cte_plan_plain_in_rs(pp, caller, plain_cx, w, ptr::null_mut(), false, false)?;
            unsafe { *plain_out = plain };
        }
        return Ok(plain);
    }
    let _ = pg_mcxt_switch(caller)?;
    if !rewrites.1 || !changed {
        trial_discard(&mut trial, None, 0, 0.0)?;
        unsafe { *best_cx = ptr::null_mut() };
        if plain.is_null() {
            plain =
                cte_plan_plain_in_rs(pp, caller, plain_cx, w, postgres, postgres.is_null(), false)?;
            unsafe { *plain_out = plain };
        }
        return Ok(plain);
    }
    if plain.is_null() {
        plain = cte_plan_plain_in_rs(pp, caller, plain_cx, w, postgres, postgres.is_null(), true)?;
        unsafe { *plain_out = plain };
    }
    let mut plain_trial = CteTrial::default();
    trial_refresh(&mut plain_trial, plain.cast())?;
    let mut psafe = backend::cte_gsets::cte_dependencies::UnionSafe::default();
    psafe.query = plain;
    psafe.walk = w;
    psafe.flags = 1;
    psafe.execute()?;
    if psafe.safe == 0 || (rewrites.3 && !rewrites.2 && found == 0 && plain_trial.has_scope) {
        trial_discard(&mut trial, None, 0, 0.0)?;
        unsafe { *best_cx = ptr::null_mut() };
        return Ok(plain);
    }
    let alt_retry = if full_join_order && hoisted == 0 && enable_hj {
        pg_copy_object(alt.cast())?
    } else {
        ptr::null_mut()
    };
    let mut plain_cost = stmt_total_cost(plain.cast());
    plan_with_fences(
        PlannerParams { parse: alt, ..pp },
        alt_orig,
        fences,
        w,
        &mut rewrites,
        &mut trial,
        caller,
        plain_cost,
        true,
    )?;
    let mut agg_ok = alt_agg_ok(w, rewrites.4, &plain_trial, &trial)?;
    let mut order_ok = alternative_order_ok(w.cast(), plain.cast(), &trial)?;
    if agg_ok && !order_ok && !alt_retry.is_null() {
        let mut sw = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::JoinShape; root: plain.cast(), left: trial.stmt.cast(), right: w);
        sw.execute()?;
        if sw.equal != 0 {
            let sc = stmt_total_cost(trial.stmt);
            trial_reset_arms(&mut trial, sc, plain_cost)?;
            query::hashjoin(false);
            let retry_res = plan_with_fences(
                PlannerParams {
                    parse: alt_retry,
                    ..pp
                },
                alt_orig,
                fences,
                w,
                &mut rewrites,
                &mut trial,
                caller,
                plain_cost,
                false,
            );
            query::hashjoin(enable_hj);
            retry_res?;
            agg_ok = alt_agg_ok(w, rewrites.4, &plain_trial, &trial)?;
            order_ok = alternative_order_ok(w.cast(), plain.cast(), &trial)?;
        }
    }
    let fuzz = if union_collapsed || mat_agg {
        1.0
    } else {
        CTE_COST_FUZZ
    };
    let take = if order_ok {
        if agg_ok {
            (!rewrites.3 || trial.has_scope)
                && (forced
                    || (!union_collapsed && !rewrites.1)
                    || plan_no_costlier_plain_rs(
                        trial.stmt.cast_const().cast(),
                        plain,
                        fuzz,
                        Some(&mut plain_cost),
                    )?)
        } else {
            let ppsi = query::tail::pstmt_info(plain.cast());
            let tpsi = query::tail::pstmt_info(trial.stmt.cast());
            !union_collapsed
                && rewrites.2
                && !agg_force
                && !plan_no_costlier_rs(ppsi.plan, tpsi.plan, CTE_COST_FUZZ)?
        }
    } else {
        false
    };
    if take {
        unsafe { *best_cx = trial.cx };
        return Ok(trial.stmt.cast());
    }
    let adaptive_ok =
        union_collapsed && fences.is_null() && !full_join_order && raising_empty && !agg_force;
    if order_ok && adaptive_ok && (!rewrites.3 || trial.has_scope) {
        let routed = plan_adaptive_alt(
            pp,
            w,
            false,
            trial.cx,
            caller,
            plain,
            trial.stmt.cast_const().cast(),
        )?;
        if !routed.is_null() {
            unsafe { *best_cx = trial.cx };
            return Ok(routed);
        }
    }
    let cost_arm = if order_ok {
        if trial.has_scope && !plain_trial.has_scope {
            Some("scope")
        } else if agg_ok && !plain_trial.has_agg && (!rewrites.3 || trial.has_scope) {
            Some("single")
        } else {
            None
        }
    } else {
        None
    };
    let prop = if order_ok {
        (if !plain_trial.has_agg {
            CTE_PROPAGATE_SINGLE
        } else {
            0
        }) | (if !plain_trial.has_scope {
            CTE_PROPAGATE_SCOPE
        } else {
            0
        })
    } else {
        0
    };
    trial_discard(&mut trial, cost_arm, prop, plain_cost)?;
    unsafe { *best_cx = ptr::null_mut() };
    Ok(plain)
}
pub(super) fn plan_dim_alt_rs(
    pp: PlannerParams,
    orig_parse: *const PgNode,
    w: *mut PgNode,
    mark_dimensions: bool,
    cx: *mut sift_abi::HostMemCtx,
    mut plain: *mut PgNode,
    plain_out: *mut *mut PgNode,
    plain_cx: *mut *mut sift_abi::HostMemCtx,
) -> Result<*mut PgNode, SiftError> {
    let mut trial = sift_pg_base::req!(CteTrial; cx);
    let mut pcx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    let caller = pg_mcxt_switch(trial.cx)?;
    let (alt, fences) = prepare_fences(pp.parse, w)?;
    let mut wi = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::WalkFlags; walk: w);
    wi.execute()?;
    let union_collapsed = (wi.flags & 1) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let raising_empty = (wi.flags & 32) != 0;
    let scope_dims = (wi.flags & 64) != 0;
    let plain_dim = (wi.flags & 128) != 0;
    if !plain.is_null() && !union_collapsed && plain_dim {
        let mut plain_check = CteTrial::default();
        trial_refresh(&mut plain_check, plain.cast())?;
        if plain_check.has_agg && (plain_check.has_scope || !mark_dimensions) {
            let _ = pg_mcxt_switch(caller)?;
            trial_discard(&mut trial, None, 0, stmt_total_cost(plain.cast()))?;
            return Ok(plain);
        }
    }
    let mut rewrites = cte_rewrite_rs(alt, wi.fences as i32, wi.skipped as i32, union_collapsed)?;
    let _ = pg_mcxt_switch(caller)?;
    plan_with_fences(
        PlannerParams { parse: alt, ..pp },
        pp.parse,
        fences,
        w,
        &mut rewrites,
        &mut trial,
        caller,
        stmt_total_cost(plain.cast()),
        true,
    )?;
    let mut own_plain = false;
    if plain.is_null() {
        if !plain_out.is_null() && !unsafe { *plain_out }.is_null() {
            plain = unsafe { *plain_out };
            own_plain = true;
        } else {
            let mut tsafe = backend::cte_gsets::cte_dependencies::UnionSafe::default();
            tsafe.query = trial.stmt.cast();
            tsafe.walk = w;
            tsafe.flags = 0;
            tsafe.execute()?;
            if alternative_order_ok(w.cast(), ptr::null(), &trial)?
                && tsafe.safe != 0
                && trial.has_agg
            {
                let mut skip_plain =
                    trial.has_scope || stmt_has_dominated_sift_agg(trial.stmt.cast())?;
                if !skip_plain {
                    let mut comp = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::CompetingIndex; root: trial.stmt.cast(), relation: orig_parse.cast_mut().cast());
                    comp.execute()?;
                    skip_plain = comp.found == 0;
                }
                if skip_plain {
                    return Ok(trial.stmt.cast());
                }
            }
            let (p_stmt, p_cx) = plan_in_cx(
                PlannerParams {
                    parse: orig_parse.cast_mut(),
                    ..pp
                },
                caller,
                "sift plain plan",
                true,
            )?;
            plain = p_stmt;
            own_plain = true;
            if !plain_out.is_null() && !plain_cx.is_null() {
                unsafe {
                    *plain_out = plain;
                    *plain_cx = p_cx.cast();
                }
            } else {
                pcx = p_cx.cast();
            }
        }
    }
    let mut plain_trial = CteTrial::default();
    trial_refresh(&mut plain_trial, plain.cast())?;
    let gf = query::guc_flags();
    let agg_force = (gf.flags & (1 << 4)) != 0;
    let new_scope = trial.has_scope && !plain_trial.has_scope;
    let ppsi = query::tail::pstmt_info(plain.cast());
    let tpsi = query::tail::pstmt_info(trial.stmt.cast());
    let cheaper_union = scope_dims
        && !plain_dim
        && !agg_force
        && !plan_no_costlier_rs(ppsi.plan, tpsi.plan, CTE_COST_FUZZ)?;
    let mut psafe = backend::cte_gsets::cte_dependencies::UnionSafe::default();
    psafe.query = plain;
    psafe.walk = w;
    psafe.flags = 1;
    psafe.execute()?;
    let mut tsafe = backend::cte_gsets::cte_dependencies::UnionSafe::default();
    tsafe.query = trial.stmt.cast();
    tsafe.walk = w;
    tsafe.flags = 0;
    tsafe.execute()?;
    let safe =
        alternative_order_ok(w.cast(), plain.cast(), &trial)? && psafe.safe != 0 && tsafe.safe != 0;
    let mut plain_cost = stmt_total_cost(plain.cast());
    let fuzz = if union_collapsed { 1.0 } else { CTE_COST_FUZZ };
    let result = if safe
        && (new_scope
            || ((union_collapsed || cheaper_union || !plain_trial.has_agg) && trial.has_agg))
        && plan_no_costlier_plain_rs(
            trial.stmt.cast_const().cast(),
            plain,
            fuzz,
            Some(&mut plain_cost),
        )? {
        trial.stmt.cast()
    } else {
        let adaptive_ok =
            union_collapsed && fences.is_null() && !full_join_order && raising_empty && !agg_force;
        let routed = if safe && adaptive_ok {
            plan_adaptive_alt(
                PlannerParams {
                    parse: orig_parse.cast_mut(),
                    ..pp
                },
                w,
                mark_dimensions,
                trial.cx,
                caller,
                plain,
                trial.stmt.cast_const().cast(),
            )?
        } else {
            ptr::null_mut()
        };
        if !routed.is_null() {
            routed
        } else {
            trial_discard(&mut trial, None, 0, plain_cost)?;
            if own_plain { ptr::null_mut() } else { plain }
        }
    };
    if !pcx.is_null() {
        pg_mcxt_delete(pcx)?;
    }
    Ok(result)
}
pub(super) fn plan_lateral_share_alt_rs(
    pp: PlannerParams,
    lat: *mut PgNode,
    lcx: *mut sift_abi::HostMemCtx,
    memo: *mut PgNode,
    join_origins: *const PgNode,
    caller: *mut sift_abi::HostMemCtx,
    best: *mut PgNode,
    best_cx: *mut sift_abi::HostMemCtx,
    mut plain: *const PgNode,
) -> Result<*mut PgNode, SiftError> {
    let mut trial = sift_pg_base::req!(CteTrial; cx: lcx);
    let _ = pg_mcxt_switch(trial.cx)?;
    let plain_q = if plain.is_null() && !join_origins.is_null() {
        pg_copy_object(lat.cast())?
    } else {
        ptr::null_mut()
    };
    let mut lw_a = backend::cte_gsets::cte_dependencies::LocalWalk {
        query: lat,
        walk: memo,
        filters: join_origins.cast_mut(),
    };
    lw_a.execute()?;
    let lw = lw_a.query;
    cte_inline_ctes_rs(lat, lw, false, false)?;
    let mut wi = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::WalkFlags; walk: lw);
    wi.execute()?;
    if (wi.flags & 256) == 0 {
        let _ = pg_mcxt_switch(caller);
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(best);
    }
    let (alt, fences) = prepare_fences(lat, lw)?;
    let mut rewrites = cte_rewrite_rs(alt, wi.fences as i32, wi.skipped as i32, false)?;
    let best_cost = stmt_total_cost(best.cast());
    plan_with_fences(
        PlannerParams { parse: alt, ..pp },
        lat,
        fences,
        lw,
        &mut rewrites,
        &mut trial,
        caller,
        best_cost,
        true,
    )?;
    let mut wi2 = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::WalkFlags; walk: lw);
    wi2.execute()?;
    if (wi2.flags & 4) != 0 && plain.is_null() {
        let _ = pg_mcxt_switch(trial.cx)?;
        backend::cte_gsets::cte_dependencies::TagInputs {
            query: plain_q,
            walk: lw,
        }
        .execute()?;
        plain = plan_postgres_rs(PlannerParams {
            parse: plain_q,
            ..pp
        })?;
        let _ = pg_mcxt_switch(caller)?;
    }
    let mut tc = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::StoreCost; query: trial.stmt.cast(), plan: lw);
    tc.execute()?;
    let extra = tc.cost;
    let order_ok = alternative_order_ok(lw.cast(), plain.cast(), &trial)?;
    let tpsi = query::tail::pstmt_info(trial.stmt.cast());
    let bpsi = query::tail::pstmt_info(best.cast());
    let pd = backend::sift_range::compare_paths(tpsi.plan, bpsi.plan)?;
    if cte_lateral_beats(
        order_ok,
        pd.left_disabled as i32,
        pd.right_disabled as i32,
        pd.left_cost,
        extra,
        pd.right_cost,
        CTE_COST_FUZZ,
    ) {
        if !best_cx.is_null() {
            pg_mcxt_delete(best_cx)?;
        }
        return Ok(trial.stmt.cast());
    }
    trial_discard(&mut trial, None, 0, best_cost)?;
    Ok(best)
}
fn query_matches_union_buckets_shape(q: *mut PgNode) -> bool {
    let qi = query::query_info(q);
    let ql = query::query_lists(q);
    if qi.command != CMD_SELECT
        || ql.set_operations.is_null()
        || (qi.flags & 1) != 0
        || !ql.groups.is_null()
        || !ql.grouping_sets.is_null()
    {
        return false;
    }
    let nrtes = list_len(qi.rtable.cast());
    if nrtes < 2 {
        return false;
    }
    let mut sub_arm_found = false;
    for i in 0..nrtes {
        let rti = query::rte_info(list_nth(qi.rtable.cast(), i));
        if rti.kind != RTE_SUBQUERY || rti.subquery.is_null() {
            return false;
        }
        let aqi = query::query_info(rti.subquery);
        if aqi.command != CMD_SELECT || (aqi.flags & 1) == 0 || list_len(aqi.rtable.cast()) != 1 {
            return false;
        }
        let base_rti = query::rte_info(list_nth(aqi.rtable.cast(), 0));
        if base_rti.kind != RTE_RELATION {
            return false;
        }
        sub_arm_found = true;
    }
    sub_arm_found
}
fn query_has_setops_walk(n: *mut PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let tag = node_tag(n.cast());
    if tag == TAG_QUERY {
        if query_matches_union_buckets_shape(n) {
            return Ok(true);
        }
        return pg_query_walk(n, QTW_EXAMINE_RTES_BEFORE, &mut query_has_setops_walk);
    }
    if tag == TAG_RTE {
        let rti = query::rte_info(n.cast());
        if rti.kind == RTE_SUBQUERY && !rti.subquery.is_null() {
            return query_has_setops_walk(rti.subquery);
        }
    }
    Ok(false)
}
pub(super) fn plan_union_buckets_alt_rs(
    pp: PlannerParams,
    caller: *mut sift_abi::HostMemCtx,
) -> Result<*mut PgNode, SiftError> {
    if !query_has_setops_walk(pp.parse)? {
        return Ok(ptr::null_mut());
    }
    let mut ca = backend::cte_gsets::NamedContext::default();
    ca.parent = caller;
    let nm = "sift union buckets plan";
    ca.name = nm.as_ptr().cast_mut().cast();
    ca.length = nm.len() as u64;
    ca.execute()?;
    let mut trial = sift_pg_base::req!(CteTrial; cx: ca.parent);
    let _ = pg_mcxt_switch(trial.cx)?;
    let alt = pg_copy_object(pp.parse.cast())?;
    let mut ub = sift_pg_base::req!(backend::cte_gsets::cte_dependencies::UnionBudget; query: alt);
    ub.execute()?;
    let ok = ub.allowed != 0;
    let max_arms = ub.count as i32;
    if !ok {
        let _ = pg_mcxt_switch(caller);
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(ptr::null_mut());
    }
    let gf = query::guc_flags();
    let agg_force = (gf.flags & (1 << 4)) != 0;
    let run_trial_base = |t: &mut CteTrial| -> Result<(), SiftError> {
        t.saved = arms_save_rs();
        let _ = pg_mcxt_switch(t.cx)?;
        let result = pp.hybrid_plan(alt.cast());
        pg_mcxt_switch(caller)?;
        trial_refresh(t, result?.cast())
    };
    if max_arms < 4 {
        let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", false)?;
        run_trial_base(&mut trial)?;
        let mut plain_cost = stmt_total_cost(plain.cast());
        if trial.has_agg
            && (agg_force
                || plan_no_costlier_plain_rs(
                    trial.stmt.cast_const().cast(),
                    plain,
                    1.0,
                    Some(&mut plain_cost),
                )?)
        {
            pg_mcxt_delete(pcx.cast())?;
            return Ok(trial.stmt.cast());
        }
        trial_discard(&mut trial, None, 0, plain_cost)?;
        return Ok(plain);
    }
    run_trial_base(&mut trial)?;
    if !trial.has_agg {
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(ptr::null_mut());
    }
    if agg_force {
        return Ok(trial.stmt.cast());
    }
    let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", true)?;
    let mut plain_cost = stmt_total_cost(plain.cast());
    if plan_no_costlier_plain_rs(
        trial.stmt.cast_const().cast(),
        plain,
        1.0,
        Some(&mut plain_cost),
    )? {
        pg_mcxt_delete(pcx.cast())?;
        return Ok(trial.stmt.cast());
    }
    trial_discard(&mut trial, None, 0, plain_cost)?;
    pg_mcxt_delete(pcx.cast())?;
    Ok(ptr::null_mut())
}
