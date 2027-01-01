use super::backend;
use super::backend::query;
use super::cte::{
    CteTrial, PlannerParams, alt_agg_ok, alternative_order_ok, cte_inline_ctes_rs, cte_plan_plain_in_rs, plan_in_cx,
    plan_postgres_rs, plan_with_fences, prepare_fences, stmt_total_cost, trial_discard, trial_refresh,
    trial_reset_arms,
};
use super::read_plan::{plan_no_costlier_plain_rs, plan_no_costlier_rs};
use super::refuse::arms_save_rs;
use super::rules_cte::cte_rewrite_rs;
use super::{node_tag, pg_copy_object, pg_equal, pg_mcxt_delete, pg_query_walk};
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use core::ptr;
use sift_abi::{HostMemCtx, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sift_planner::cte_lateral_beats;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type CxOpt<'a> = Option<PgRef<'a, HostMemCtx>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

const CTE_COST_FUZZ: f64 = 1.01;
const CTE_PROPAGATE_SINGLE: u32 = 1 << 0;
const CTE_PROPAGATE_SCOPE: u32 = 1 << 1;

fn stmt_has_dominated_sift_agg(stmt: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(stmt) = stmt else {
        return Ok(false);
    };
    let mut found = false;
    crate::plan::cte::tree::stmt_walk(stmt.as_ptr(), &mut |p, _| {
        if node_tag(p) == super::PB_TAG_CUSTOM_SCAN && super::misc_plan::has_agg_spec_rs(p) {
            let da = backend::sift_range::derived_sources(p)?;
            if da.preagg != 0 || da.list_preagg != 0 {
                found = true;
                return Ok(crate::plan::cte::tree::PlanWalkAct::Stop);
            }
        }
        Ok(crate::plan::cte::tree::PlanWalkAct::Continue)
    })?;
    Ok(found)
}
fn plan_adaptive_alt<'a>(
    pp: PlannerParams<'a>,
    w: NodeOpt<'a>,
    mark_dimensions: bool,
    cx: CxOpt<'a>,
    caller: CxOpt<'a>,
    plain: NodeOpt<'a>,
    rewritten: Option<PgRef<'a, sys::PlannedStmt>>,
) -> Result<NodeOpt<'a>, SiftError> {
    let aw = backend::cte_gsets::cte_dependencies::new_walk(w)?;
    let mut acx = None;
    let (alt_snap, _acx_guard) = super::cte::cte_prepare_variant_guard(
        pp.parse,
        caller,
        c"sift adaptive alt snap",
        true,
        mark_dimensions,
        aw,
        &mut acx,
    )?;
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(aw);
    let _ = cte_rewrite_rs(ptr_of(alt_snap), wi.fences as i32, wi.skipped as i32, (wi.flags & 1) != 0)?;
    drop(_acx_guard);
    let res = backend::cte_gsets::cte_dependencies::copy_values(pp, alt_snap, cx, caller, plain, rewritten);
    let _ = pg_mcxt_delete(ptr_of(acx));
    res
}
pub(super) fn plan_cte_alt_rs<'a>(
    pp: PlannerParams<'a>,
    alt_orig: NodeOpt<'a>,
    w: NodeOpt<'a>,
    caller: CxOpt<'a>,
    cx: CxOpt<'a>,
    plain_out: &mut NodeOpt<'a>,
    plain_cx: &mut CxOpt<'a>,
    best_cx: &mut CxOpt<'a>,
    postgres: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    let _cx_guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(cx)) };
    let (alt, fences) = prepare_fences(alt_orig, w)?;
    let mut plain = *plain_out;
    let mut trial = CteTrial { cx, ..Default::default() };
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    let union_collapsed = (wi.flags & 1) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let bounded_u = (wi.flags & 8) != 0;
    let mat_agg = (wi.flags & 16) != 0;
    let raising_empty = (wi.flags & 32) != 0;
    let found = wi.fences as i32;
    let scope_keys = wi.skipped as i32;
    let hoisted = wi.hits as i32;
    let pruned_only_cand = postgres.is_none()
        && found == 0
        && !union_collapsed
        && crate::plan::cte::exports::sift_cte_prune_materialized_outputs(alt)?;
    let mut rewrites = cte_rewrite_rs(ptr_of(alt), found, scope_keys, union_collapsed)?;
    let only_pruned = pruned_only_cand && !rewrites.0 && !rewrites.1 && !rewrites.2 && !rewrites.3 && !rewrites.4;
    let changed = only_pruned || ((rewrites.0 || rewrites.1) && !pg_equal(ptr_of(alt), ptr_of(pp.parse))?);
    let gf = query::guc_flags();
    let agg_force = (gf.flags & (1 << 4)) != 0;
    let enable_hj = (gf.flags & (1 << 9)) != 0;
    let forced = agg_force && (!union_collapsed || bounded_u);
    if postgres.is_none() && (only_pruned || (!rewrites.1 && rewrites.0 && changed)) {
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
            *best_cx = trial.cx;
            return Ok(trial.stmt);
        }
        drop(_cx_guard);
        trial_discard(&mut trial, None, 0, 0.0)?;
        *best_cx = None;
        if plain.is_none() {
            plain = cte_plan_plain_in_rs(pp, caller, plain_cx, w, None, false, false)?;
            *plain_out = plain;
        }
        return Ok(plain);
    }
    drop(_cx_guard);
    if !rewrites.1 || !changed {
        trial_discard(&mut trial, None, 0, 0.0)?;
        *best_cx = None;
        if plain.is_none() {
            plain = cte_plan_plain_in_rs(pp, caller, plain_cx, w, postgres, postgres.is_none(), false)?;
            *plain_out = plain;
        }
        return Ok(plain);
    }
    if plain.is_none() {
        plain = cte_plan_plain_in_rs(pp, caller, plain_cx, w, postgres, postgres.is_none(), true)?;
        *plain_out = plain;
    }
    let mut plain_trial = CteTrial::default();
    trial_refresh(&mut plain_trial, plain)?;
    if !backend::cte_gsets::cte_dependencies::union_safe(plain, w, true)
        || (rewrites.3 && !rewrites.2 && found == 0 && plain_trial.has_scope)
    {
        trial_discard(&mut trial, None, 0, 0.0)?;
        *best_cx = None;
        return Ok(plain);
    }
    let alt_retry = if full_join_order && hoisted == 0 && enable_hj {
        // SAFETY: `pg_copy_object` returns a live copied `Query`.
        unsafe { PgRef::from_raw(pg_copy_object(ptr_of(alt))?) }
    } else {
        None
    };
    let mut plain_cost = stmt_total_cost(plain);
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
    let mut order_ok = alternative_order_ok(w, plain, &trial)?;
    if agg_ok && !order_ok && alt_retry.is_some() {
        if backend::cte_gsets::cte_dependencies::join_order(plain, trial.stmt, w, true)? {
            let sc = stmt_total_cost(trial.stmt);
            trial_reset_arms(&mut trial, sc, plain_cost)?;
            query::hashjoin(false);
            let retry_res = plan_with_fences(
                PlannerParams { parse: alt_retry, ..pp },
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
            order_ok = alternative_order_ok(w, plain, &trial)?;
        }
    }
    let fuzz = if union_collapsed || mat_agg { 1.0 } else { CTE_COST_FUZZ };
    let take = if order_ok {
        if agg_ok {
            (!rewrites.3 || trial.has_scope)
                && (forced
                    || (!union_collapsed && !rewrites.1)
                    || plan_no_costlier_plain_rs(
                        ptr_of(trial.stmt).cast_const(),
                        ptr_of(plain),
                        fuzz,
                        Some(&mut plain_cost),
                    )?)
        } else {
            let ppsi = query::tail::pstmt_info(ptr_of(plain));
            let tpsi = query::tail::pstmt_info(ptr_of(trial.stmt));
            !union_collapsed && rewrites.2 && !agg_force && !plan_no_costlier_rs(ppsi.plan, tpsi.plan, CTE_COST_FUZZ)?
        }
    } else {
        false
    };
    if take {
        *best_cx = trial.cx;
        return Ok(trial.stmt);
    }
    let adaptive_ok = union_collapsed && fences.is_none() && !full_join_order && raising_empty && !agg_force;
    if order_ok && adaptive_ok && (!rewrites.3 || trial.has_scope) {
        // SAFETY: `trial.stmt` is null or a live `PlannedStmt`.
        let rewritten = unsafe { PgRef::from_raw(ptr_of(trial.stmt).cast()) };
        let routed = plan_adaptive_alt(pp, w, false, trial.cx, caller, plain, rewritten)?;
        if routed.is_some() {
            *best_cx = trial.cx;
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
        (if !plain_trial.has_agg { CTE_PROPAGATE_SINGLE } else { 0 })
            | (if !plain_trial.has_scope { CTE_PROPAGATE_SCOPE } else { 0 })
    } else {
        0
    };
    trial_discard(&mut trial, cost_arm, prop, plain_cost)?;
    *best_cx = None;
    Ok(plain)
}
pub(super) fn plan_dim_alt_rs<'a>(
    pp: PlannerParams<'a>,
    orig_parse: NodeOpt<'a>,
    w: NodeOpt<'a>,
    mark_dimensions: bool,
    cx: CxOpt<'a>,
    mut plain: NodeOpt<'a>,
    plain_out: Option<&mut NodeOpt<'a>>,
    plain_cx: Option<&mut CxOpt<'a>>,
) -> Result<NodeOpt<'a>, SiftError> {
    let mut trial = CteTrial { cx, ..Default::default() };
    let mut pcx: CxOpt<'a> = None;
    // SAFETY: `mcxt_current` returns the live current PostgreSQL memory context.
    let caller: CxOpt<'a> = unsafe { PgRef::from_raw(sift_pg_base::pg::mcxt_current()) };
    let _trial_guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(trial.cx)) };
    let (alt, fences) = prepare_fences(pp.parse, w)?;
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    let union_collapsed = (wi.flags & 1) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let raising_empty = (wi.flags & 32) != 0;
    let scope_dims = (wi.flags & 64) != 0;
    let plain_dim = (wi.flags & 128) != 0;
    if plain.is_some() && !union_collapsed && plain_dim {
        let mut plain_check = CteTrial::default();
        trial_refresh(&mut plain_check, plain)?;
        if plain_check.has_agg && (plain_check.has_scope || !mark_dimensions) {
            drop(_trial_guard);
            trial_discard(&mut trial, None, 0, stmt_total_cost(plain))?;
            return Ok(plain);
        }
    }
    let mut rewrites = cte_rewrite_rs(ptr_of(alt), wi.fences as i32, wi.skipped as i32, union_collapsed)?;
    drop(_trial_guard);
    plan_with_fences(
        PlannerParams { parse: alt, ..pp },
        pp.parse,
        fences,
        w,
        &mut rewrites,
        &mut trial,
        caller,
        stmt_total_cost(plain),
        true,
    )?;
    let mut own_plain = false;
    if plain.is_none() {
        if let Some(p) = plain_out.as_deref().copied().flatten() {
            plain = Some(p);
            own_plain = true;
        } else {
            if alternative_order_ok(w, None, &trial)?
                && backend::cte_gsets::cte_dependencies::union_safe(trial.stmt, w, false)
                && trial.has_agg
            {
                let mut skip_plain = trial.has_scope || stmt_has_dominated_sift_agg(trial.stmt)?;
                if !skip_plain {
                    if let Some(stmt) = trial.stmt {
                        skip_plain = !sift_plan_ir::cte::policy_driver::run_fact_has_competing_index(
                            &mut crate::plan::bridge::query_tree::PlannerTree::default(),
                            stmt,
                            orig_parse,
                        )?;
                    }
                }
                if skip_plain {
                    return Ok(trial.stmt);
                }
            }
            let (p_stmt, p_cx) =
                plan_in_cx(PlannerParams { parse: orig_parse, ..pp }, caller, "sift plain plan", true)?;
            plain = p_stmt;
            own_plain = true;
            if let (Some(po), Some(pc)) = (plain_out, plain_cx) {
                *po = plain;
                *pc = p_cx;
            } else {
                pcx = p_cx;
            }
        }
    }
    let mut plain_trial = CteTrial::default();
    trial_refresh(&mut plain_trial, plain)?;
    let gf = query::guc_flags();
    let agg_force = (gf.flags & (1 << 4)) != 0;
    let new_scope = trial.has_scope && !plain_trial.has_scope;
    let ppsi = query::tail::pstmt_info(ptr_of(plain));
    let tpsi = query::tail::pstmt_info(ptr_of(trial.stmt));
    let cheaper_union =
        scope_dims && !plain_dim && !agg_force && !plan_no_costlier_rs(ppsi.plan, tpsi.plan, CTE_COST_FUZZ)?;
    let safe = alternative_order_ok(w, plain, &trial)?
        && backend::cte_gsets::cte_dependencies::union_safe(plain, w, true)
        && backend::cte_gsets::cte_dependencies::union_safe(trial.stmt, w, false);
    let mut plain_cost = stmt_total_cost(plain);
    let fuzz = if union_collapsed { 1.0 } else { CTE_COST_FUZZ };
    let result = if safe
        && (new_scope || ((union_collapsed || cheaper_union || !plain_trial.has_agg) && trial.has_agg))
        && plan_no_costlier_plain_rs(ptr_of(trial.stmt).cast_const(), ptr_of(plain), fuzz, Some(&mut plain_cost))?
    {
        trial.stmt
    } else {
        let adaptive_ok = union_collapsed && fences.is_none() && !full_join_order && raising_empty && !agg_force;
        let routed = if safe && adaptive_ok {
            // SAFETY: `trial.stmt` is null or a live `PlannedStmt`.
            let rewritten = unsafe { PgRef::from_raw(ptr_of(trial.stmt).cast()) };
            plan_adaptive_alt(
                PlannerParams { parse: orig_parse, ..pp },
                w,
                mark_dimensions,
                trial.cx,
                caller,
                plain,
                rewritten,
            )?
        } else {
            None
        };
        if routed.is_some() {
            routed
        } else {
            trial_discard(&mut trial, None, 0, plain_cost)?;
            if own_plain { None } else { plain }
        }
    };
    if let Some(pcx) = pcx {
        pg_mcxt_delete(pcx.as_ptr())?;
    }
    Ok(result)
}
pub(super) fn plan_lateral_share_alt_rs<'a>(
    pp: PlannerParams<'a>,
    lat: NodeOpt<'a>,
    lcx: CxOpt<'a>,
    memo: NodeOpt<'a>,
    join_origins: NodeOpt<'a>,
    caller: CxOpt<'a>,
    best: NodeOpt<'a>,
    best_cx: CxOpt<'a>,
    mut plain: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    let mut trial = CteTrial { cx: lcx, ..Default::default() };
    let _trial_guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(trial.cx)) };
    let plain_q = if plain.is_none() && join_origins.is_some() {
        // SAFETY: `pg_copy_object` returns a live copied `Query`.
        unsafe { PgRef::from_raw(pg_copy_object(ptr_of(lat))?) }
    } else {
        None
    };
    let lw = backend::cte_gsets::cte_dependencies::local_walk(lat, memo, join_origins)?;
    cte_inline_ctes_rs(lat, lw, false, false)?;
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(lw);
    if (wi.flags & 256) == 0 {
        drop(_trial_guard);
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(best);
    }
    let (alt, fences) = prepare_fences(lat, lw)?;
    let mut rewrites = cte_rewrite_rs(ptr_of(alt), wi.fences as i32, wi.skipped as i32, false)?;
    drop(_trial_guard);
    let best_cost = stmt_total_cost(best);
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
    let wi2 = backend::cte_gsets::cte_dependencies::walk_flags(lw);
    if (wi2.flags & 4) != 0 && plain.is_none() {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(trial.cx)) };
        backend::cte_gsets::cte_dependencies::tag_inputs(plain_q, lw)?;
        plain = plan_postgres_rs(PlannerParams { parse: plain_q, ..pp })?;
    }
    let extra = backend::cte_gsets::cte_dependencies::store_cost(trial.stmt, lw)?;
    let order_ok = alternative_order_ok(lw, plain, &trial)?;
    let tpsi = query::tail::pstmt_info(ptr_of(trial.stmt));
    let bpsi = query::tail::pstmt_info(ptr_of(best));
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
        if let Some(best_cx) = best_cx {
            pg_mcxt_delete(best_cx.as_ptr())?;
        }
        return Ok(trial.stmt);
    }
    trial_discard(&mut trial, None, 0, best_cost)?;
    Ok(best)
}
fn query_matches_union_buckets_shape(q: PgRef<'_, sys::Query>) -> bool {
    if q.command_type() != sys::CmdType::CMD_SELECT
        || q.set_operations().is_none()
        || q.has_aggs()
        || !q.group_clause().is_empty()
        || !q.grouping_sets().is_empty()
    {
        return false;
    }
    let rtable = q.rtable();
    if rtable.len() < 2 {
        return false;
    }
    let mut sub_arm_found = false;
    for rte in rtable.of::<sys::RangeTblEntry>() {
        if rte.rtekind() != sys::RTEKind::RTE_SUBQUERY {
            return false;
        }
        let Some(sub) = rte.subquery() else {
            return false;
        };
        if sub.command_type() != sys::CmdType::CMD_SELECT || !sub.has_aggs() || sub.rtable().len() != 1 {
            return false;
        }
        let Some(base_rte) = sub.rtable().get(0).and_then(PgRef::cast::<sys::RangeTblEntry>) else {
            return false;
        };
        if base_rte.rtekind() != sys::RTEKind::RTE_RELATION {
            return false;
        }
        sub_arm_found = true;
    }
    sub_arm_found
}
fn query_has_setops_walk(n: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    if let Some(q) = n.cast::<sys::Query>() {
        if query_matches_union_buckets_shape(q) {
            return Ok(true);
        }
        return pg_query_walk(q.as_ptr().cast(), QTW_EXAMINE_RTES_BEFORE, &mut |child| {
            // SAFETY: `child` is null or a live PG node passed by `pg_query_walk`.
            query_has_setops_walk(unsafe { PgRef::from_raw(child.cast()) })
        });
    }
    if let Some(rte) = n.cast::<sys::RangeTblEntry>()
        && rte.rtekind() == sys::RTEKind::RTE_SUBQUERY
        && let Some(sub) = rte.subquery()
    {
        return query_has_setops_walk(Some(sub.node()));
    }
    Ok(false)
}
pub(super) fn plan_union_buckets_alt_rs<'a>(
    pp: PlannerParams<'a>,
    caller: CxOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    // SAFETY: `pp.parse` is null or a live `Query` node.
    if !query_has_setops_walk(unsafe { PgRef::from_raw(ptr_of(pp.parse).cast()) })? {
        return Ok(None);
    }
    let cx = backend::cte_gsets::named_context(caller, "sift union buckets plan")?;
    let mut trial = CteTrial { cx, ..Default::default() };
    let (alt, ok, max_arms) = {
        let _trial_guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(trial.cx)) };
        // SAFETY: `pg_copy_object` returns a live copied `Query`.
        let alt = unsafe { PgRef::from_raw(pg_copy_object(ptr_of(pp.parse))?) };
        let (ok, max_arms) = backend::cte_gsets::cte_dependencies::union_budget(alt)?;
        (alt, ok, max_arms)
    };
    if !ok {
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(None);
    }
    let gf = query::guc_flags();
    let agg_force = (gf.flags & (1 << 4)) != 0;
    let run_trial_base = |t: &mut CteTrial<'a>| -> Result<(), SiftError> {
        // SAFETY: `arms_save_rs` returns a live saved-arms snapshot or null.
        t.saved = unsafe { PgRef::from_raw(arms_save_rs()) };
        let result = {
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(t.cx)) };
            pp.hybrid_plan(alt)?
        };
        trial_refresh(t, result)
    };
    if max_arms < 4 {
        let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", false)?;
        run_trial_base(&mut trial)?;
        let mut plain_cost = stmt_total_cost(plain);
        if trial.has_agg
            && (agg_force
                || plan_no_costlier_plain_rs(
                    ptr_of(trial.stmt).cast_const(),
                    ptr_of(plain),
                    1.0,
                    Some(&mut plain_cost),
                )?)
        {
            if let Some(pcx) = pcx {
                pg_mcxt_delete(pcx.as_ptr())?;
            }
            return Ok(trial.stmt);
        }
        trial_discard(&mut trial, None, 0, plain_cost)?;
        return Ok(plain);
    }
    run_trial_base(&mut trial)?;
    if !trial.has_agg {
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(None);
    }
    if agg_force {
        return Ok(trial.stmt);
    }
    let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", true)?;
    let mut plain_cost = stmt_total_cost(plain);
    if plan_no_costlier_plain_rs(ptr_of(trial.stmt).cast_const(), ptr_of(plain), 1.0, Some(&mut plain_cost))? {
        if let Some(pcx) = pcx {
            pg_mcxt_delete(pcx.as_ptr())?;
        }
        return Ok(trial.stmt);
    }
    trial_discard(&mut trial, None, 0, plain_cost)?;
    if let Some(pcx) = pcx {
        pg_mcxt_delete(pcx.as_ptr())?;
    }
    Ok(None)
}
