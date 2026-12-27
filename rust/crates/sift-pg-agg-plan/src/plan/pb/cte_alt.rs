//! Replaces the 4 CTE alternative trial drivers from `src/host_pg/plan_bridge_cte.c`:
//! `cte_plan_cte_alternative`, `cte_plan_dimension_alternative`,
//! `cte_plan_lateral_share_alternative`, and `cte_plan_union_buckets_alternative`.

use crate::plan::pb::leaf_helpers::{pb_op1, pb_op2, pb_op3, pb_q0, pb_q1, pb_slice_ro, set_p};
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;
use sift_planner::cte_lateral_beats;

use super::cte::{
    CteTrial, PlannerParams, alt_agg_ok, alternative_order_ok, cte_inline_ctes_rs,
    cte_plan_plain_in_rs, plan_in_cx, plan_postgres_rs, plan_with_fences, prepare_fences,
    stmt_total_cost, trial_discard, trial_refresh, trial_reset_arms,
};
use super::read_plan::{plan_no_costlier_plain_rs, plan_no_costlier_rs};
use super::refuse::arms_save_rs;
use super::rules_cte::cte_rewrite_rs;
use super::{
    PB_CALL_CTE_PLAN_CTE_ALT, PB_CALL_CTE_PLAN_DIM_ALT, PB_CALL_CTE_PLAN_LATERAL_ALT,
    PB_CALL_CTE_PLAN_UNION_ALT, PB_TAG_QUERY as TAG_QUERY, PB_TAG_RTE as TAG_RTE, PBO_CTE_PG,
    PBO_SIFT_PLAN_CALL, PBQ_GUC_FLAGS, PBQ_PSTMT_INFO, PBQ_QUERY_LISTS, PBQ_RTE_INFO,
    PBQ_SET_GLOBAL_BOOL, SiftPbLeafArgs, node_tag, pb_op, pb_q, pg_copy_object, pg_equal,
    pg_mcxt_delete, pg_mcxt_switch, pg_query_walk,
};

const CTE_COST_FUZZ: f64 = 1.01;
const CTE_PROPAGATE_SINGLE: u32 = 1 << 0;
const CTE_PROPAGATE_SCOPE: u32 = 1 << 1;
use crate::plan::consts::{QTW_EXAMINE_RTES_BEFORE, RTE_SUBQUERY_WORD as RTE_SUBQUERY};

fn plan_adaptive_alt(
    pp: PlannerParams,
    w: *mut c_void,
    mark_dimensions: bool,
    cx: *mut c_void,
    caller: *mut c_void,
    plain: *const c_void,
    rewritten: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let aw_a = pb_op1(PBO_CTE_PG, 31, w)?;
    let aw = aw_a.p[0];
    let mut acx: *mut c_void = ptr::null_mut();
    let alt_snap = super::cte::cte_prepare_variant_rs(
        pp.parse,
        caller,
        c"sift adaptive alt snap".as_ptr().cast(),
        true,
        mark_dimensions,
        aw,
        &raw mut acx,
    )?;
    let wi = pb_op1(PBO_CTE_PG, 8, aw)?;
    let _ = cte_rewrite_rs(alt_snap, wi.i[0] as i32, wi.i[1] as i32, (wi.u[0] & 1) != 0)?;
    let _ = pg_mcxt_switch(caller)?;
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 21; // sift_agg_try_adaptive_key_plan(...)
    a.p[0] = pp.parse;
    a.p[1] = pp.query_string.cast_mut();
    a.p[2] = pp.bound_params;
    a.p[3] = alt_snap;
    a.p[4] = cx;
    a.p[5] = caller;
    a.p[6] = plain.cast_mut();
    a.p[7] = rewritten.cast_mut();
    a.u[7] = pp.explain_state as usize as u64;
    a.i[0] = pp.cursor_options as i64;
    let res = pb_op(PBO_CTE_PG, &mut a);
    let _ = pg_mcxt_delete(acx);
    res?;
    Ok(a.p[0])
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_cte_alt_rs(
    pp: PlannerParams,
    alt_orig: *mut c_void,
    w: *mut c_void,
    caller: *mut c_void,
    cx: *mut c_void,
    plain_out: *mut *mut c_void,
    plain_cx: *mut *mut c_void,
    best_cx: *mut *mut c_void,
    postgres: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let _ = pg_mcxt_switch(cx)?;
    let (alt, fences) = prepare_fences(alt_orig, w)?;
    // SAFETY: caller provides valid `plain_out` and `best_cx`.
    let mut plain = unsafe { *plain_out };
    let mut trial = CteTrial {
        cx,
        ..Default::default()
    };
    let wi = pb_op1(PBO_CTE_PG, 8, w)?;
    let union_collapsed = (wi.u[0] & 1) != 0;
    let full_join_order = (wi.u[0] & 4) != 0;
    let bounded_u = (wi.u[0] & 8) != 0;
    let mat_agg = (wi.u[0] & 16) != 0;
    let raising_empty = (wi.u[0] & 32) != 0;
    let found = wi.i[0] as i32;
    let scope_keys = wi.i[1] as i32;
    let hoisted = wi.i[2] as i32;

    let mut rewrites = cte_rewrite_rs(alt, found, scope_keys, union_collapsed)?;
    let changed = (rewrites.0 || rewrites.1) && !pg_equal(alt, pp.parse)?;

    let gf = pb_q0(PBQ_GUC_FLAGS);
    let agg_force = (gf.u[0] & (1 << 4)) != 0;
    let enable_hj = (gf.u[0] & (1 << 9)) != 0;
    let forced = agg_force && (!union_collapsed || bounded_u);

    if postgres.is_null() && !rewrites.1 && rewrites.0 && changed {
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
            // SAFETY: caller provides writable `best_cx`.
            unsafe { *best_cx = trial.cx };
            return Ok(trial.stmt);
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
    trial_refresh(&mut plain_trial, plain)?;
    let mut psafe = SiftPbLeafArgs::default();
    psafe.u[0] = 15; // union_scans_safe(plain, ..., true)
    psafe.p[0] = plain;
    psafe.p[1] = w;
    psafe.u[1] = 1;
    pb_op(PBO_CTE_PG, &mut psafe)?;
    if psafe.u[0] == 0 || (rewrites.3 && !rewrites.2 && found == 0 && plain_trial.has_scope) {
        trial_discard(&mut trial, None, 0, 0.0)?;
        unsafe { *best_cx = ptr::null_mut() };
        return Ok(plain);
    }
    let alt_retry = if full_join_order && hoisted == 0 && enable_hj {
        pg_copy_object(alt)?
    } else {
        ptr::null_mut()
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
    if agg_ok && !order_ok && !alt_retry.is_null() {
        let sw = pb_op3(PBO_CTE_PG, 22, plain, trial.stmt, w)?;
        if sw.u[0] != 0 {
            let sc = stmt_total_cost(trial.stmt);
            trial_reset_arms(&mut trial, sc, plain_cost)?;
            let mut sg = SiftPbLeafArgs::default();
            sg.u[0] = 2; // enable_hashjoin = false
            sg.u[1] = 0;
            pb_q(PBQ_SET_GLOBAL_BOOL, &mut sg);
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
            sg.u[1] = u64::from(enable_hj);
            pb_q(PBQ_SET_GLOBAL_BOOL, &mut sg);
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
                    || plan_no_costlier_plain_rs(trial.stmt, plain, fuzz, Some(&mut plain_cost))?)
        } else {
            let (mut ppsi, mut tpsi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
            ppsi.p[0] = plain;
            tpsi.p[0] = trial.stmt;
            pb_q(PBQ_PSTMT_INFO, &mut ppsi);
            pb_q(PBQ_PSTMT_INFO, &mut tpsi);
            !union_collapsed
                && rewrites.2
                && !agg_force
                && !plan_no_costlier_rs(ppsi.p[0], tpsi.p[0], CTE_COST_FUZZ)?
        }
    } else {
        false
    };
    if take {
        unsafe { *best_cx = trial.cx };
        return Ok(trial.stmt);
    }
    let adaptive_ok =
        union_collapsed && fences.is_null() && !full_join_order && raising_empty && !agg_force;
    if order_ok && adaptive_ok && (!rewrites.3 || trial.has_scope) {
        let routed = plan_adaptive_alt(pp, w, false, trial.cx, caller, plain, trial.stmt)?;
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

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_dim_alt_rs(
    pp: PlannerParams,
    orig_parse: *const c_void,
    w: *mut c_void,
    mark_dimensions: bool,
    cx: *mut c_void,
    mut plain: *mut c_void,
    plain_out: *mut *mut c_void,
    plain_cx: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut trial = CteTrial {
        cx,
        ..Default::default()
    };
    let mut pcx: *mut c_void = ptr::null_mut();
    let caller = pg_mcxt_switch(trial.cx)?;
    let (alt, fences) = prepare_fences(pp.parse, w)?;
    let wi = pb_op1(PBO_CTE_PG, 8, w)?;
    let union_collapsed = (wi.u[0] & 1) != 0;
    let full_join_order = (wi.u[0] & 4) != 0;
    let raising_empty = (wi.u[0] & 32) != 0;
    let scope_dims = (wi.u[0] & 64) != 0;
    let plain_dim = (wi.u[0] & 128) != 0;
    let mut rewrites = cte_rewrite_rs(alt, wi.i[0] as i32, wi.i[1] as i32, union_collapsed)?;
    let _ = pg_mcxt_switch(caller)?;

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
    if plain.is_null() {
        if !plain_out.is_null() && !unsafe { *plain_out }.is_null() {
            plain = unsafe { *plain_out };
            own_plain = true;
        } else {
            let mut tsafe = SiftPbLeafArgs::default();
            tsafe.u[0] = 15;
            tsafe.p[0] = trial.stmt;
            tsafe.p[1] = w;
            tsafe.u[1] = 0;
            pb_op(PBO_CTE_PG, &mut tsafe)?;
            let comp = pb_op2(PBO_CTE_PG, 23, trial.stmt, orig_parse.cast_mut())?;
            if alternative_order_ok(w, ptr::null(), &trial)?
                && tsafe.u[0] != 0
                && trial.has_agg
                && comp.u[0] == 0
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
                unsafe {
                    *plain_out = plain;
                    *plain_cx = p_cx;
                }
            } else {
                pcx = p_cx;
            }
        }
    }
    let mut plain_trial = CteTrial::default();
    trial_refresh(&mut plain_trial, plain)?;
    let gf = pb_q0(PBQ_GUC_FLAGS);
    let agg_force = (gf.u[0] & (1 << 4)) != 0;

    let new_scope = trial.has_scope && !plain_trial.has_scope;
    let (mut ppsi, mut tpsi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    ppsi.p[0] = plain;
    tpsi.p[0] = trial.stmt;
    pb_q(PBQ_PSTMT_INFO, &mut ppsi);
    pb_q(PBQ_PSTMT_INFO, &mut tpsi);
    let cheaper_union = scope_dims
        && !plain_dim
        && !agg_force
        && !plan_no_costlier_rs(ppsi.p[0], tpsi.p[0], CTE_COST_FUZZ)?;
    let mut psafe = SiftPbLeafArgs::default();
    psafe.u[0] = 15;
    psafe.p[0] = plain;
    psafe.p[1] = w;
    psafe.u[1] = 1;
    pb_op(PBO_CTE_PG, &mut psafe)?;
    let mut tsafe = SiftPbLeafArgs::default();
    tsafe.u[0] = 15;
    tsafe.p[0] = trial.stmt;
    tsafe.p[1] = w;
    tsafe.u[1] = 0;
    pb_op(PBO_CTE_PG, &mut tsafe)?;
    let safe = alternative_order_ok(w, plain, &trial)? && psafe.u[0] != 0 && tsafe.u[0] != 0;
    let mut plain_cost = stmt_total_cost(plain);
    let fuzz = if union_collapsed { 1.0 } else { CTE_COST_FUZZ };

    let result = if safe
        && (new_scope
            || ((union_collapsed || cheaper_union || !plain_trial.has_agg) && trial.has_agg))
        && plan_no_costlier_plain_rs(trial.stmt, plain, fuzz, Some(&mut plain_cost))?
    {
        trial.stmt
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

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_lateral_share_alt_rs(
    pp: PlannerParams,
    lat: *mut c_void,
    lcx: *mut c_void,
    memo: *mut c_void,
    join_origins: *const c_void,
    caller: *mut c_void,
    best: *mut c_void,
    best_cx: *mut c_void,
    mut plain: *const c_void,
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
    let lw_a = pb_op3(PBO_CTE_PG, 24, lat, memo, join_origins.cast_mut())?;
    let lw = lw_a.p[0];
    cte_inline_ctes_rs(lat, lw, false, false)?;
    let wi = pb_op1(PBO_CTE_PG, 8, lw)?;
    if (wi.u[0] & 256) == 0 {
        let _ = pg_mcxt_switch(caller);
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(best);
    }
    let (alt, fences) = prepare_fences(lat, lw)?;
    let mut rewrites = cte_rewrite_rs(alt, wi.i[0] as i32, wi.i[1] as i32, false)?;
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
    let wi2 = pb_op1(PBO_CTE_PG, 8, lw)?;
    if (wi2.u[0] & 4) != 0 && plain.is_null() {
        let _ = pg_mcxt_switch(trial.cx)?;
        let _tg = pb_op2(PBO_CTE_PG, 16, plain_q, lw)?;
        plain = plan_postgres_rs(PlannerParams {
            parse: plain_q,
            ..pp
        })?;
        let _ = pg_mcxt_switch(caller)?;
    }
    let tc = pb_op2(PBO_CTE_PG, 25, trial.stmt, lw)?;
    let extra = tc.d[0];
    let order_ok = alternative_order_ok(lw, plain, &trial)?;
    let (mut tpsi, mut bpsi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    tpsi.p[0] = trial.stmt;
    bpsi.p[0] = best;
    pb_q(PBQ_PSTMT_INFO, &mut tpsi);
    pb_q(PBQ_PSTMT_INFO, &mut bpsi);
    let pd = pb_op2(PBO_SIFT_PLAN_CALL, 16, tpsi.p[0], bpsi.p[0])?;
    if cte_lateral_beats(
        order_ok,
        pd.i[0] as i32,
        pd.i[1] as i32,
        pd.d[0],
        extra,
        pd.d[1],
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
        let ql = pb_q1(PBQ_QUERY_LISTS, n);
        if !ql.p[7].is_null() {
            return Ok(true);
        }
        return pg_query_walk(n, QTW_EXAMINE_RTES_BEFORE, &mut query_has_setops_walk);
    }
    if tag == TAG_RTE {
        let rti = pb_q1(PBQ_RTE_INFO, n);
        if rti.u[0] == RTE_SUBQUERY && !rti.p[2].is_null() {
            return query_has_setops_walk(rti.p[2]);
        }
    }
    Ok(false)
}

pub(super) fn plan_union_buckets_alt_rs(
    pp: PlannerParams,
    caller: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if !query_has_setops_walk(pp.parse)? {
        return Ok(ptr::null_mut());
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 4;
    ca.p[0] = caller;
    let nm = "sift union buckets plan";
    ca.p[1] = nm.as_ptr().cast_mut().cast();
    ca.u[1] = nm.len() as u64;
    pb_op(PBO_CTE_PG, &mut ca)?;
    let mut trial = CteTrial {
        cx: ca.p[0],
        ..Default::default()
    };
    let _ = pg_mcxt_switch(trial.cx)?;
    let alt = pg_copy_object(pp.parse)?;
    let ub = pb_op1(PBO_CTE_PG, 26, alt)?;
    let ok = ub.u[0] != 0;
    let max_arms = ub.i[0] as i32;
    if !ok {
        let _ = pg_mcxt_switch(caller);
        trial_discard(&mut trial, None, 0, 0.0)?;
        return Ok(ptr::null_mut());
    }
    let gf = pb_q0(PBQ_GUC_FLAGS);
    let agg_force = (gf.u[0] & (1 << 4)) != 0;

    let run_trial_base = |t: &mut CteTrial| -> Result<(), SiftError> {
        t.saved = arms_save_rs();
        let _ = pg_mcxt_switch(t.cx)?;
        let mut hb = SiftPbLeafArgs::default();
        hb.u[0] = 27; // sift_hybrid_plan_base(alt, ...)
        hb.p[0] = alt;
        hb.p[1] = pp.query_string.cast_mut();
        hb.p[2] = pp.bound_params;
        hb.u[7] = pp.explain_state as usize as u64;
        hb.i[0] = pp.cursor_options as i64;
        let r = pb_op(PBO_CTE_PG, &mut hb);
        let _ = pg_mcxt_switch(caller);
        r?;
        trial_refresh(t, hb.p[0])
    };

    if max_arms < 4 {
        let (plain, pcx) = plan_in_cx(pp, caller, "sift union buckets base", false)?;
        run_trial_base(&mut trial)?;
        let mut plain_cost = stmt_total_cost(plain);
        if trial.has_agg
            && (agg_force
                || plan_no_costlier_plain_rs(trial.stmt, plain, 1.0, Some(&mut plain_cost))?)
        {
            pg_mcxt_delete(pcx)?;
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
        pg_mcxt_delete(pcx)?;
        return Ok(trial.stmt);
    }
    trial_discard(&mut trial, None, 0, plain_cost)?;
    pg_mcxt_delete(pcx)?;
    Ok(ptr::null_mut())
}

pub fn dispatch_alt(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let pp = PlannerParams::from_args(a);
    let extra = |n| unsafe { pb_slice_ro::<*mut c_void>(a.p[7], n) };
    let res = match op {
        PB_CALL_CTE_PLAN_CTE_ALT => {
            let ex = extra(7);
            plan_cte_alt_rs(
                pp,
                ex[0],
                ex[1],
                ex[2],
                ex[3],
                ex[4].cast(),
                ex[5].cast(),
                ex[6].cast(),
                a.p[3],
            )
        }
        PB_CALL_CTE_PLAN_DIM_ALT => {
            let ex = extra(6);
            plan_dim_alt_rs(
                pp,
                ex[0],
                ex[1],
                a.u[0] != 0,
                ex[2],
                ex[3],
                ex[4].cast(),
                ex[5].cast(),
            )
        }
        PB_CALL_CTE_PLAN_LATERAL_ALT => {
            let ex = extra(8);
            plan_lateral_share_alt_rs(pp, ex[0], ex[1], ex[2], ex[3], ex[4], ex[5], ex[6], ex[7])
        }
        PB_CALL_CTE_PLAN_UNION_ALT => plan_union_buckets_alt_rs(pp, a.p[3]),
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("unknown cte op {op}"),
            });
        }
    };
    set_p(a, res)
}
