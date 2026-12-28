use super::backend;
use super::backend::query;
use super::cte::{
    CteTrial, PlanWithFencesArgs, PlannerParams, alt_agg_ok, alternative_order_ok,
    cte_inline_ctes_rs, cte_plan_plain_in_rs, plan_in_cx, plan_postgres_rs, plan_with_fences,
    prepare_fences, stmt_total_cost, trial_discard, trial_refresh, trial_reset_arms,
};
use super::read_plan::{plan_no_costlier_plain_rs, plan_no_costlier_rs};
use super::refuse::arms_save_rs;
use super::rules_cte::cte_rewrite_rs;
use super::{
    PB_TAG_QUERY as TAG_QUERY, PB_TAG_RTE as TAG_RTE, node_tag, pg_copy_object, pg_equal,
    pg_mcxt_delete, pg_mcxt_switch, pg_query_walk,
};
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_planner::cte_lateral_beats;
const CTE_COST_FUZZ: f64 = 1.01;
const CTE_PROPAGATE_SINGLE: u32 = 1 << 0;
const CTE_PROPAGATE_SCOPE: u32 = 1 << 1;
use crate::plan::consts::{QTW_EXAMINE_RTES_BEFORE, RTE_SUBQUERY_WORD as RTE_SUBQUERY};
fn plan_adaptive_alt(
    pp: PlannerParams,
    w: *mut c_void,
    mark_dimensions: bool,
    cx: *mut sift_abi::HostMemCtx,
    caller: *mut sift_abi::HostMemCtx,
    plain: *const c_void,
    rewritten: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let mut aw_a = backend::cte_gsets::cte_dependencies::NewWalk { walk: w };
    aw_a.execute()?;
    let (aw, mut acx) = (aw_a.walk, ptr::null_mut());
    let alt_snap = super::cte::cte_prepare_variant_rs(
        pp.parse,
        caller,
        c"sift adaptive alt snap".as_ptr().cast(),
        true,
        mark_dimensions,
        aw,
        &raw mut acx,
    )?;
    let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
        walk: aw,
        ..Default::default()
    };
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
    a.context = alt_snap;
    a.plan = cx.cast();
    a.alternative = caller.cast();
    a.stats = plain.cast_mut();
    a.extra = rewritten.cast_mut();
    a.explain_state = pp.explain_state;
    a.cursor_options = pp.cursor_options as i64;
    let res = a.execute();
    let _ = pg_mcxt_delete(acx);
    res?;
    Ok(a.query)
}
pub(super) struct PlanCteAltRsArgs {
    pub(super) pp: PlannerParams,
    pub(super) alt_orig: *mut c_void,
    pub(super) w: *mut c_void,
    pub(super) caller: *mut sift_abi::HostMemCtx,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) plain_out: *mut *mut c_void,
    pub(super) plain_cx: *mut *mut sift_abi::HostMemCtx,
    pub(super) best_cx: *mut *mut sift_abi::HostMemCtx,
    pub(super) postgres: *mut c_void,
}
pub(super) fn plan_cte_alt_rs(
    PlanCteAltRsArgs {
        pp,
        alt_orig,
        w,
        caller,
        cx,
        plain_out,
        plain_cx,
        best_cx,
        postgres,
    }: PlanCteAltRsArgs,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let _ = pg_mcxt_switch(cx)?;
        let (alt, fences) = prepare_fences(alt_orig, w)?;
        let mut plain = *plain_out;
        let mut trial = CteTrial {
            cx,
            ..Default::default()
        };
        let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
            walk: w,
            ..Default::default()
        };
        wi.execute()?;
        let union_collapsed = (wi.flags & 1) != 0;
        let full_join_order = (wi.flags & 4) != 0;
        let bounded_u = (wi.flags & 8) != 0;
        let mat_agg = (wi.flags & 16) != 0;
        let raising_empty = (wi.flags & 32) != 0;
        let (found, scope_keys, hoisted) = (wi.fences as i32, wi.skipped as i32, wi.hits as i32);
        let mut rewrites = cte_rewrite_rs(alt, found, scope_keys, union_collapsed)?;
        let changed = (rewrites.0 || rewrites.1) && !pg_equal(alt, pp.parse)?;
        let gf = query::guc_flags();
        let agg_force = (gf.flags & (1 << 4)) != 0;
        let enable_hj = (gf.flags & (1 << 9)) != 0;
        let forced = agg_force && (!union_collapsed || bounded_u);
        if postgres.is_null() && !rewrites.1 && rewrites.0 && changed {
            plan_with_fences(PlanWithFencesArgs {
                pp: PlannerParams { parse: alt, ..pp },
                alt_orig,
                fences,
                w,
                rewrites: &mut rewrites,
                trial: &mut trial,
                caller,
                plain_cost: 0.0,
                save_arms: true,
            })?;
            if trial.has_agg {
                *best_cx = trial.cx;
                return Ok(trial.stmt);
            }
            trial_discard(&mut trial, None, 0, 0.0)?;
            *best_cx = ptr::null_mut();
            if plain.is_null() {
                plain =
                    cte_plan_plain_in_rs(pp, caller, plain_cx, w, ptr::null_mut(), false, false)?;
                *plain_out = plain;
            }
            return Ok(plain);
        }
        let _ = pg_mcxt_switch(caller)?;
        if !rewrites.1 || !changed {
            trial_discard(&mut trial, None, 0, 0.0)?;
            *best_cx = ptr::null_mut();
            if plain.is_null() {
                plain = cte_plan_plain_in_rs(
                    pp,
                    caller,
                    plain_cx,
                    w,
                    postgres,
                    postgres.is_null(),
                    false,
                )?;
                *plain_out = plain;
            }
            return Ok(plain);
        }
        if plain.is_null() {
            plain =
                cte_plan_plain_in_rs(pp, caller, plain_cx, w, postgres, postgres.is_null(), true)?;
            *plain_out = plain;
        }
        let mut plain_trial = CteTrial::default();
        trial_refresh(&mut plain_trial, plain)?;
        let mut psafe = backend::cte_gsets::cte_dependencies::UnionSafe::default();
        psafe.query = plain;
        psafe.walk = w;
        psafe.flags = 1;
        psafe.execute()?;
        if psafe.safe == 0 || (rewrites.3 && !rewrites.2 && found == 0 && plain_trial.has_scope) {
            trial_discard(&mut trial, None, 0, 0.0)?;
            *best_cx = ptr::null_mut();
            return Ok(plain);
        }
        let alt_retry = if full_join_order && hoisted == 0 && enable_hj {
            pg_copy_object(alt)?
        } else {
            ptr::null_mut()
        };
        let mut plain_cost = stmt_total_cost(plain);
        plan_with_fences(PlanWithFencesArgs {
            pp: PlannerParams { parse: alt, ..pp },
            alt_orig,
            fences,
            w,
            rewrites: &mut rewrites,
            trial: &mut trial,
            caller,
            plain_cost,
            save_arms: true,
        })?;
        let mut agg_ok = alt_agg_ok(w, rewrites.4, &plain_trial, &trial)?;
        let mut order_ok = alternative_order_ok(w, plain, &trial)?;
        if agg_ok && !order_ok && !alt_retry.is_null() {
            let mut sw = backend::cte_gsets::cte_dependencies::JoinShape {
                root: plain,
                left: trial.stmt,
                right: w,
                ..Default::default()
            };
            sw.execute()?;
            if sw.equal != 0 {
                let sc = stmt_total_cost(trial.stmt);
                trial_reset_arms(&mut trial, sc, plain_cost)?;
                query::hashjoin(false);
                let retry_res = plan_with_fences(PlanWithFencesArgs {
                    pp: PlannerParams {
                        parse: alt_retry,
                        ..pp
                    },
                    alt_orig,
                    fences,
                    w,
                    rewrites: &mut rewrites,
                    trial: &mut trial,
                    caller,
                    plain_cost,
                    save_arms: false,
                });
                query::hashjoin(enable_hj);
                retry_res?;
                agg_ok = alt_agg_ok(w, rewrites.4, &plain_trial, &trial)?;
                order_ok = alternative_order_ok(w, plain, &trial)?;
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
                            trial.stmt,
                            plain,
                            fuzz,
                            Some(&mut plain_cost),
                        )?)
            } else {
                let ppsi = query::tail::pstmt_info(plain);
                let tpsi = query::tail::pstmt_info(trial.stmt);
                !union_collapsed
                    && rewrites.2
                    && !agg_force
                    && !plan_no_costlier_rs(ppsi.plan, tpsi.plan, CTE_COST_FUZZ)?
            }
        } else {
            false
        };
        if take {
            *best_cx = trial.cx;
            return Ok(trial.stmt);
        }
        let adaptive_ok =
            union_collapsed && fences.is_null() && !full_join_order && raising_empty && !agg_force;
        if order_ok && adaptive_ok && (!rewrites.3 || trial.has_scope) {
            let routed = plan_adaptive_alt(pp, w, false, trial.cx, caller, plain, trial.stmt)?;
            if !routed.is_null() {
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
        *best_cx = ptr::null_mut();
        Ok(plain)
    }
}
pub(super) struct PlanDimAltRsArgs {
    pub(super) pp: PlannerParams,
    pub(super) orig_parse: *const c_void,
    pub(super) w: *mut c_void,
    pub(super) mark_dimensions: bool,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) plain: *mut c_void,
    pub(super) plain_out: *mut *mut c_void,
    pub(super) plain_cx: *mut *mut sift_abi::HostMemCtx,
}
pub(super) fn plan_dim_alt_rs(
    PlanDimAltRsArgs {
        pp,
        orig_parse,
        w,
        mark_dimensions,
        cx,
        mut plain,
        plain_out,
        plain_cx,
    }: PlanDimAltRsArgs,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut trial = CteTrial {
            cx,
            ..Default::default()
        };
        let mut pcx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let caller = pg_mcxt_switch(trial.cx)?;
        let (alt, fences) = prepare_fences(pp.parse, w)?;
        let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
            walk: w,
            ..Default::default()
        };
        wi.execute()?;
        let union_collapsed = (wi.flags & 1) != 0;
        let full_join_order = (wi.flags & 4) != 0;
        let raising_empty = (wi.flags & 32) != 0;
        let scope_dims = (wi.flags & 64) != 0;
        let plain_dim = (wi.flags & 128) != 0;
        let mut rewrites =
            cte_rewrite_rs(alt, wi.fences as i32, wi.skipped as i32, union_collapsed)?;
        let _ = pg_mcxt_switch(caller)?;
        plan_with_fences(PlanWithFencesArgs {
            pp: PlannerParams { parse: alt, ..pp },
            alt_orig: pp.parse,
            fences,
            w,
            rewrites: &mut rewrites,
            trial: &mut trial,
            caller,
            plain_cost: stmt_total_cost(plain),
            save_arms: true,
        })?;
        let mut own_plain = false;
        if plain.is_null() {
            if !plain_out.is_null() && !(*plain_out).is_null() {
                plain = *plain_out;
                own_plain = true;
            } else {
                let mut tsafe = backend::cte_gsets::cte_dependencies::UnionSafe::default();
                tsafe.query = trial.stmt;
                tsafe.walk = w;
                tsafe.flags = 0;
                tsafe.execute()?;
                let mut comp = backend::cte_gsets::cte_dependencies::CompetingIndex {
                    root: trial.stmt,
                    relation: orig_parse.cast_mut(),
                    ..Default::default()
                };
                comp.execute()?;
                if alternative_order_ok(w, ptr::null(), &trial)?
                    && tsafe.safe != 0
                    && trial.has_agg
                    && comp.found == 0
                {
                    return Ok(trial.stmt);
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
                    *plain_out = plain;
                    *plain_cx = p_cx.cast();
                } else {
                    pcx = p_cx.cast();
                }
            }
        }
        let mut plain_trial = CteTrial::default();
        trial_refresh(&mut plain_trial, plain)?;
        let gf = query::guc_flags();
        let agg_force = (gf.flags & (1 << 4)) != 0;
        let new_scope = trial.has_scope && !plain_trial.has_scope;
        let ppsi = query::tail::pstmt_info(plain);
        let tpsi = query::tail::pstmt_info(trial.stmt);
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
        tsafe.query = trial.stmt;
        tsafe.walk = w;
        tsafe.flags = 0;
        tsafe.execute()?;
        let safe = alternative_order_ok(w, plain, &trial)? && psafe.safe != 0 && tsafe.safe != 0;
        let mut plain_cost = stmt_total_cost(plain);
        let fuzz = if union_collapsed { 1.0 } else { CTE_COST_FUZZ };
        let result = if safe
            && (new_scope
                || ((union_collapsed || cheaper_union || !plain_trial.has_agg) && trial.has_agg))
            && plan_no_costlier_plain_rs(trial.stmt, plain, fuzz, Some(&mut plain_cost))?
        {
            trial.stmt
        } else {
            let adaptive_ok = union_collapsed
                && fences.is_null()
                && !full_join_order
                && raising_empty
                && !agg_force;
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
                    trial.stmt,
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
}
pub(super) struct PlanLateralShareAltRsArgs {
    pub(super) pp: PlannerParams,
    pub(super) lat: *mut c_void,
    pub(super) lcx: *mut sift_abi::HostMemCtx,
    pub(super) memo: *mut c_void,
    pub(super) join_origins: *const c_void,
    pub(super) caller: *mut sift_abi::HostMemCtx,
    pub(super) best: *mut c_void,
    pub(super) best_cx: *mut sift_abi::HostMemCtx,
    pub(super) plain: *const c_void,
}
pub(super) fn plan_lateral_share_alt_rs(
    PlanLateralShareAltRsArgs {
        pp,
        lat,
        lcx,
        memo,
        join_origins,
        caller,
        best,
        best_cx,
        mut plain,
    }: PlanLateralShareAltRsArgs,
) -> Result<*mut c_void, SiftError> {
    let mut trial = CteTrial {
        cx: lcx,
        ..Default::default()
    };
    let _ = pg_mcxt_switch(trial.cx)?;
    let plain_q = if plain.is_null() && !join_origins.is_null() {
        pg_copy_object(lat)?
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
    let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
        walk: lw,
        ..Default::default()
    };
    wi.execute()?;
    if (wi.flags & 256) == 0 {
        let _ = pg_mcxt_switch(caller);
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(best);
    }
    let (alt, fences) = prepare_fences(lat, lw)?;
    let mut rewrites = cte_rewrite_rs(alt, wi.fences as i32, wi.skipped as i32, false)?;
    let best_cost = stmt_total_cost(best);
    plan_with_fences(PlanWithFencesArgs {
        pp: PlannerParams { parse: alt, ..pp },
        alt_orig: lat,
        fences,
        w: lw,
        rewrites: &mut rewrites,
        trial: &mut trial,
        caller,
        plain_cost: best_cost,
        save_arms: true,
    })?;
    let mut wi2 = backend::cte_gsets::cte_dependencies::WalkFlags {
        walk: lw,
        ..Default::default()
    };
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
    let mut tc = backend::cte_gsets::cte_dependencies::StoreCost {
        query: trial.stmt,
        plan: lw,
        ..Default::default()
    };
    tc.execute()?;
    let extra = tc.cost;
    let order_ok = alternative_order_ok(lw, plain, &trial)?;
    let tpsi = query::tail::pstmt_info(trial.stmt);
    let bpsi = query::tail::pstmt_info(best);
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
        return Ok(trial.stmt);
    }
    trial_discard(&mut trial, None, 0, best_cost)?;
    Ok(best)
}
fn query_has_setops_walk(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let tag = node_tag(n);
    if tag == TAG_QUERY {
        let ql = query::query_lists(n);
        if !ql.set_operations.is_null() {
            return Ok(true);
        }
        return pg_query_walk(n, QTW_EXAMINE_RTES_BEFORE, &mut query_has_setops_walk);
    }
    if tag == TAG_RTE {
        let rti = query::rte_info(n);
        if rti.kind == RTE_SUBQUERY && !rti.subquery.is_null() {
            return query_has_setops_walk(rti.subquery);
        }
    }
    Ok(false)
}
pub(super) fn plan_union_buckets_alt_rs(
    pp: PlannerParams,
    caller: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    if !query_has_setops_walk(pp.parse)? {
        return Ok(ptr::null_mut());
    }
    let mut ca = backend::cte_gsets::NamedContext::default();
    ca.parent = caller;
    let nm = "sift union buckets plan";
    ca.name = nm.as_ptr().cast_mut().cast();
    ca.length = nm.len() as u64;
    ca.execute()?;
    let mut trial = CteTrial {
        cx: ca.parent,
        ..Default::default()
    };
    let _ = pg_mcxt_switch(trial.cx)?;
    let alt = pg_copy_object(pp.parse)?;
    let mut ub = backend::cte_gsets::cte_dependencies::UnionBudget {
        query: alt,
        ..Default::default()
    };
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
        let result = pp.hybrid_plan(alt);
        pg_mcxt_switch(caller)?;
        trial_refresh(t, result?)
    };
    if max_arms < 4 {
        let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", false)?;
        run_trial_base(&mut trial)?;
        let mut plain_cost = stmt_total_cost(plain);
        if trial.has_agg
            && (agg_force
                || plan_no_costlier_plain_rs(trial.stmt, plain, 1.0, Some(&mut plain_cost))?)
        {
            pg_mcxt_delete(pcx.cast())?;
            return Ok(trial.stmt);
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
        return Ok(trial.stmt);
    }
    let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", true)?;
    let mut plain_cost = stmt_total_cost(plain);
    if plan_no_costlier_plain_rs(trial.stmt, plain, 1.0, Some(&mut plain_cost))? {
        pg_mcxt_delete(pcx.cast())?;
        return Ok(trial.stmt);
    }
    trial_discard(&mut trial, None, 0, plain_cost)?;
    pg_mcxt_delete(pcx.cast())?;
    Ok(ptr::null_mut())
}
