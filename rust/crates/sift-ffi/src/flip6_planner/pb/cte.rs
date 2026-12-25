//! Replaces `src/host_pg/plan_bridge_cte.c` (sections 1, 2-core, 3):
//! CTE inline marking, copy-cap accounting, fence planning, plain planning,
//! CTE variant preparation, and CTE VALUES resolution.

use core::ffi::c_void;
use core::ptr;

use crate::planner_ir_ffi::cte_ffi::sift_rs_cte_copy_cap;
use sift_host::SiftError;
use sift_planner::{cte_alt_agg_ok, cte_alt_order_ok};

use super::cte_alt::dispatch_alt;
use super::misc_plan::{is_agg_family_scan_rs, is_agg_scan_excl_join_filter_rs};
use super::refuse::{agg_refuse_rs, arms_restore_rs, arms_save_rs};
use super::rules_cte::cte_rewrite_rs;
use super::{
    PB_CALL_CTE_PLAN_PLAIN_IN, PB_CALL_CTE_PLAN_QUERY, PB_CALL_CTE_PREPARE_VARIANT,
    PB_CALL_CTE_RESOLVE_VALUES, PB_CALL_CTE_RUNS_AGG_SCAN, PBO_CTE_PG, PBO_EXPR_BUILD,
    PBO_EXPR_EXTRACT, PBO_LIST, PBO_MEM, PBO_PRED, PBO_SIFT_PLAN_CALL, PBQ_GUC_FLAGS,
    PBQ_MISC_NODE_INFO, PBQ_NODE_SET_PTR, PBQ_PLAN_INFO, PBQ_PSTMT_INFO, PBQ_QUERY_INFO,
    PBQ_QUERY_LISTS, PBQ_RTE_INFO, PBQ_SET_GLOBAL_BOOL, SiftPbLeafArgs, TAG_APPEND,
    TAG_CUSTOM_SCAN, TAG_FROMEXPR, TAG_JOINEXPR, TAG_MERGE_APPEND, TAG_QUERY, TAG_RTE, list_len,
    list_nth, node_tag, pb_op, pb_q, pg_copy_object, pg_list_free, pg_list_op, pg_mcxt_delete,
    pg_mcxt_switch, pg_pred,
};

const CTE_MAX_COPIES: i32 = 32;
const CTE_MAX_NESTED_COPIES: i32 = 8;
const CMD_SELECT: u64 = 1;
const RTE_SUBQUERY: u64 = 1;
const RTE_CTE: u64 = 6;
const JOIN_INNER: u64 = 0;
const JOIN_LEFT: u64 = 1;
const JOIN_RIGHT: u64 = 3;
const CTE_MAT_NEVER: u64 = 1;
const CTE_MAT_ALWAYS: u64 = 2;
const AGG_REFUSE_JOIN: u32 = 12;

#[derive(Copy, Clone, Default)]
pub(crate) struct CteTrial {
    pub cx: *mut c_void,
    pub stmt: *mut c_void,
    pub saved: *mut c_void,
    pub has_agg: bool,
    pub has_family: bool,
    pub has_scope: bool,
    pub has_par_append: bool,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct PlannerParams {
    pub parse: *mut c_void,
    pub query_string: *const c_void,
    pub cursor_options: i32,
    pub bound_params: *mut c_void,
}

impl PlannerParams {
    #[inline]
    pub(crate) fn from_args(a: &SiftPbLeafArgs) -> Self {
        Self {
            parse: a.p[0],
            query_string: a.p[1],
            cursor_options: a.i[0] as i32,
            bound_params: a.p[2],
        }
    }
}

pub(crate) fn cte_runs_agg_scan_rs(stmt: *const c_void) -> Result<bool, SiftError> {
    let a = super::pb_op1(PBO_CTE_PG, 0, stmt.cast_mut())?;
    Ok(a.u[0] != 0)
}

pub(crate) fn trial_refresh(t: &mut CteTrial, stmt: *mut c_void) -> Result<(), SiftError> {
    t.stmt = stmt;
    if stmt.is_null() {
        t.has_agg = false;
        t.has_family = false;
        t.has_scope = false;
        t.has_par_append = false;
        return Ok(());
    }
    let a = super::pb_op1(PBO_CTE_PG, 1, stmt)?;
    t.has_agg = (a.u[0] & 1) != 0;
    t.has_family = (a.u[0] & 2) != 0;
    t.has_scope = (a.u[0] & 4) != 0;
    t.has_par_append = (a.u[0] & 8) != 0;
    Ok(())
}

pub(crate) fn stmt_total_cost(stmt: *const c_void) -> f64 {
    if stmt.is_null() {
        return 0.0;
    }
    let psi = super::pb_q1(PBQ_PSTMT_INFO, stmt.cast_mut());
    if psi.p[0].is_null() {
        return 0.0;
    }
    let pi = super::pb_q1(PBQ_PLAN_INFO, psi.p[0]);
    pi.d[1]
}

pub(crate) fn trial_reset_arms(
    t: &mut CteTrial,
    scan_cost: f64,
    normal_cost: f64,
) -> Result<(), SiftError> {
    arms_restore_rs(t.saved, None, 0, scan_cost, normal_cost)?;
    t.saved = arms_save_rs();
    Ok(())
}

pub(crate) fn trial_discard(
    t: &mut CteTrial,
    cost_arm: Option<&str>,
    propagate_mask: u32,
    normal_cost: f64,
) -> Result<(), SiftError> {
    if !t.saved.is_null() {
        let sc = stmt_total_cost(t.stmt);
        arms_restore_rs(t.saved, cost_arm, propagate_mask, sc, normal_cost)?;
        t.saved = ptr::null_mut();
    }
    if !t.cx.is_null() {
        pg_mcxt_delete(t.cx)?;
        t.cx = ptr::null_mut();
    }
    t.stmt = ptr::null_mut();
    Ok(())
}

pub(crate) fn cte_plan_query_rs(pp: PlannerParams) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 2; // cte_prev_planner_hook ? ... : standard_planner(...)
    a.p[0] = pp.parse;
    a.p[1] = pp.query_string.cast_mut();
    a.p[2] = pp.bound_params;
    a.i[0] = pp.cursor_options as i64;
    pb_op(PBO_CTE_PG, &mut a)?;
    Ok(a.p[0])
}

pub(crate) fn plan_postgres_rs(pp: PlannerParams) -> Result<*mut c_void, SiftError> {
    let mv = super::pb_op1(PBO_CTE_PG, 3, pp.parse)?;
    let mut sg = SiftPbLeafArgs::default();
    sg.u[0] = 1; // sift_planning_without_sift_agg = true
    sg.u[1] = 1;
    pb_q(PBQ_SET_GLOBAL_BOOL, &mut sg);
    let res = cte_plan_query_rs(pp);
    sg.u[1] = 0;
    pb_q(PBQ_SET_GLOBAL_BOOL, &mut sg);
    res
}

pub(crate) fn plan_in_cx(
    pp: PlannerParams,
    caller: *mut c_void,
    name: &str,
    postgres_only: bool,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 4; // sift_mem_allocset_create(caller, name)
    ca.p[0] = caller;
    ca.p[1] = name.as_ptr().cast_mut().cast();
    ca.u[1] = name.len() as u64;
    pb_op(PBO_CTE_PG, &mut ca)?;
    let cx = ca.p[0];
    let _ = pg_mcxt_switch(cx)?;
    let res = (|| -> Result<*mut c_void, SiftError> {
        let q = pg_copy_object(pp.parse)?;
        let qpp = PlannerParams { parse: q, ..pp };
        if postgres_only {
            plan_postgres_rs(qpp)
        } else {
            cte_plan_query_rs(qpp)
        }
    })();
    let _ = pg_mcxt_switch(caller);
    Ok((res?, cx))
}

pub(crate) fn cte_inline_ctes_rs(
    q: *mut c_void,
    w: *mut c_void,
    scope_only: bool,
    mark_dimensions: bool,
) -> Result<(), SiftError> {
    super::cte_inline::cte_inline_ctes_impl(q, w, scope_only, mark_dimensions)
}

pub(crate) fn mark_cte_cb(
    q: *mut c_void,
    cte: *mut c_void,
    read: *mut c_void,
    w: *mut c_void,
) -> Result<(), SiftError> {
    super::cte_inline::mark_cte_impl(q, cte, read, w)
}

pub(crate) fn plan_scope_keys_inline(
    pp: PlannerParams,
    w: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let wi = super::pb_op1(PBO_CTE_PG, 8, w)?;
    if wi.i[1] == 0 {
        return cte_plan_query_rs(pp);
    }
    let keys = pg_copy_object(pp.parse)?;
    let kw_a = super::pb_op1(PBO_CTE_PG, 31, w)?;
    cte_inline_ctes_rs(keys, kw_a.p[0], true, false)?;
    let saved = arms_save_rs();
    let stmt = cte_plan_query_rs(PlannerParams { parse: keys, ..pp })?;
    if cte_runs_agg_scan_rs(stmt)? {
        return Ok(stmt);
    }
    arms_restore_rs(saved, None, 0, stmt_total_cost(stmt), 0.0)?;
    cte_plan_query_rs(pp)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_with_fences(
    pp: PlannerParams,
    alt_orig: *mut c_void,
    fences: *const c_void,
    w: *mut c_void,
    rewrites: &mut (bool, bool, bool, bool, bool),
    trial: &mut CteTrial,
    caller: *mut c_void,
    plain_cost: f64,
    save_arms: bool,
) -> Result<(), SiftError> {
    let n = list_len(fences);
    if save_arms {
        trial.saved = arms_save_rs();
    }
    let _ = pg_mcxt_switch(trial.cx)?;
    let res = (|| -> Result<*mut c_void, SiftError> {
        let mut run = SiftPbLeafArgs::default();
        run.u[0] = 10; // tag_join_inputs + move_readers + sift_hybrid_plan_base
        run.p[0] = pp.parse;
        run.p[1] = pp.query_string.cast_mut();
        run.p[2] = pp.bound_params;
        run.p[3] = w;
        run.i[0] = pp.cursor_options as i64;
        pb_op(PBO_CTE_PG, &mut run)?;
        let mut rewritten = run.p[0];

        for pass in 0..2 {
            if fences.is_null() {
                break;
            }
            let mut hit = SiftPbLeafArgs::default();
            hit.u[0] = 11; // sift_cte_hit_deferred_fences(rewritten, n)
            hit.p[0] = rewritten;
            hit.i[0] = n as i64;
            pb_op(PBO_CTE_PG, &mut hit)?;
            if hit.p[0].is_null() {
                break;
            }
            let partial = pass == 0 && (hit.i[0] as i32) < n;
            if !trial.saved.is_null() {
                trial_reset_arms(trial, stmt_total_cost(rewritten), plain_cost)?;
            }
            let mut wr = SiftPbLeafArgs::default();
            wr.u[0] = 12; // wrap/tag/copy/restore deferred fences + bms_free(hits)
            wr.p[0] = fences.cast_mut();
            wr.p[1] = hit.p[0];
            wr.p[2] = alt_orig;
            wr.u[1] = u64::from(partial);
            pb_op(PBO_CTE_PG, &mut wr)?;
            let plan_q = wr.p[0];

            let wi = super::pb_op1(PBO_CTE_PG, 8, w)?;
            *rewrites = cte_rewrite_rs(plan_q, wi.i[0] as i32, wi.i[1] as i32, (wi.u[0] & 1) != 0)?;

            let mut run2 = SiftPbLeafArgs::default();
            run2.u[0] = 10;
            run2.p[0] = plan_q;
            run2.p[1] = pp.query_string.cast_mut();
            run2.p[2] = pp.bound_params;
            run2.p[3] = w;
            run2.i[0] = pp.cursor_options as i64;
            pb_op(PBO_CTE_PG, &mut run2)?;
            rewritten = run2.p[0];
            if !partial {
                break;
            }
        }
        Ok(rewritten)
    })();
    let _ = pg_mcxt_switch(caller);
    let rewritten = res?;
    trial_refresh(trial, rewritten)
}

pub(crate) fn prepare_fences(
    alt: *mut c_void,
    w: *mut c_void,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let a = super::pb_op2(PBO_CTE_PG, 13, alt, w)?;
    Ok((a.p[0], a.p[1]))
}

pub(crate) fn alternative_order_ok(
    w: *mut c_void,
    plain: *const c_void,
    trial: &CteTrial,
) -> Result<bool, SiftError> {
    let wi = super::pb_op1(PBO_CTE_PG, 8, w)?;
    let serial_append = (wi.u[0] & 2) != 0;
    let full_join_order = (wi.u[0] & 4) != 0;
    let bounded_u = (wi.u[0] & 8) != 0;
    let hoisted = wi.i[2] as i32;
    let same_order = if full_join_order && hoisted == 0 && !bounded_u {
        let so = super::pb_op3(PBO_CTE_PG, 14, plain.cast_mut(), trial.stmt, w)?;
        so.u[0] != 0
    } else {
        false
    };
    Ok(cte_alt_order_ok(
        serial_append,
        trial.has_par_append,
        full_join_order,
        hoisted,
        bounded_u,
        same_order,
    ))
}

pub(crate) fn alt_agg_ok(
    w: *mut c_void,
    left_partials: bool,
    plain: &CteTrial,
    trial: &CteTrial,
) -> Result<bool, SiftError> {
    let wi = super::pb_op1(PBO_CTE_PG, 8, w)?;
    let union_collapsed = (wi.u[0] & 1) != 0;
    let safe = if trial.has_agg {
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 15; // sift_agg_union_scans_safe(trial.stmt, w->union_raising_rels, false)
        sa.p[0] = trial.stmt;
        sa.p[1] = w;
        sa.u[1] = 0;
        pb_op(PBO_CTE_PG, &mut sa)?;
        sa.u[0] != 0
    } else {
        false
    };
    Ok(cte_alt_agg_ok(
        trial.has_agg,
        safe,
        union_collapsed,
        left_partials,
        trial.has_family,
        plain.has_family,
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn cte_plan_plain_in_rs(
    pp: PlannerParams,
    caller: *mut c_void,
    plain_cx: *mut *mut c_void,
    w: *mut c_void,
    postgres: *mut c_void,
    scope_inline: bool,
    isolate: bool,
) -> Result<*mut c_void, SiftError> {
    if isolate {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 4;
        ca.p[0] = caller;
        let name = "sift plain plan";
        ca.p[1] = name.as_ptr().cast_mut().cast();
        ca.u[1] = name.len() as u64;
        pb_op(PBO_CTE_PG, &mut ca)?;
        // SAFETY: caller provides writable `plain_cx`.
        unsafe { *plain_cx = ca.p[0] };
        let _ = pg_mcxt_switch(ca.p[0])?;
    }
    let res = (|| -> Result<*mut c_void, SiftError> {
        if !postgres.is_null() {
            let pg_q = pg_copy_object(postgres)?;
            let tg = super::pb_op2(PBO_CTE_PG, 16, pg_q, w)?;
            plan_postgres_rs(PlannerParams { parse: pg_q, ..pp })
        } else if scope_inline {
            let q = if isolate {
                pg_copy_object(pp.parse)?
            } else {
                pp.parse
            };
            plan_scope_keys_inline(PlannerParams { parse: q, ..pp }, w)
        } else {
            let q = if isolate {
                pg_copy_object(pp.parse)?
            } else {
                pp.parse
            };
            cte_plan_query_rs(PlannerParams { parse: q, ..pp })
        }
    })();
    if isolate {
        let _ = pg_mcxt_switch(caller);
    }
    res
}

pub(crate) fn cte_prepare_variant_rs(
    parse: *const c_void,
    caller: *mut c_void,
    cx_name: *const c_void,
    has_cte: bool,
    mark_dimensions: bool,
    w: *mut c_void,
    cx_out: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let ca = super::pb_op2(PBO_CTE_PG, 17, caller, cx_name.cast_mut())?;
    let cx = ca.p[0];
    // SAFETY: caller provides writable `cx_out`.
    unsafe { *cx_out = cx };
    let _ = pg_mcxt_switch(cx)?;
    let q = pg_copy_object(parse)?;
    if has_cte {
        let pr = super::pb_op2(PBO_CTE_PG, 18, q, w)?;
        cte_inline_ctes_rs(q, w, false, mark_dimensions)?;
    }
    Ok(q)
}

fn collect_inner_join_quals(n: *const c_void, quals: &mut *mut c_void) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let tag = node_tag(n);
    if tag == TAG_FROMEXPR {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, n.cast_mut(), 20);
        for i in 0..list_len(mi.p[0]) {
            collect_inner_join_quals(list_nth(mi.p[0], i), quals)?;
        }
        if !mi.p[1].is_null() {
            let ex = super::pb_op1(PBO_EXPR_EXTRACT, 9, mi.p[1])?;
            *quals = pg_list_op(4, *quals, ex.p[0])?;
        }
    } else if tag == TAG_JOINEXPR {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, n.cast_mut(), 21);
        if mi.u[0] == JOIN_INNER {
            collect_inner_join_quals(mi.p[0], quals)?;
            collect_inner_join_quals(mi.p[1], quals)?;
            if !mi.p[2].is_null() {
                let ex = super::pb_op1(PBO_EXPR_EXTRACT, 9, mi.p[2])?;
                *quals = pg_list_op(4, *quals, ex.p[0])?;
            }
        } else if mi.u[0] == JOIN_LEFT {
            collect_inner_join_quals(mi.p[0], quals)?;
        } else if mi.u[0] == JOIN_RIGHT {
            collect_inner_join_quals(mi.p[1], quals)?;
        }
    }
    Ok(())
}

fn resolve_values_rtes_rs(
    q: *mut c_void,
    outer_queries: *const c_void,
) -> Result<*mut c_void, SiftError> {
    if q.is_null() {
        return Ok(q);
    }
    let mut copy: *mut c_void = ptr::null_mut();
    let ql = super::pb_q1(PBQ_QUERY_LISTS, q);
    if !ql.p[6].is_null() {
        let fi = super::pb_q_sub(PBQ_MISC_NODE_INFO, ql.p[6], 20);
        let mut has_join = false;
        for i in 0..list_len(fi.p[0]) {
            if node_tag(list_nth(fi.p[0], i)) == TAG_JOINEXPR {
                has_join = true;
                break;
            }
        }
        if has_join {
            let mut jquals: *mut c_void = ptr::null_mut();
            collect_inner_join_quals(ql.p[6], &mut jquals)?;
            if !jquals.is_null() {
                copy = pg_copy_object(q)?;
                let ex = super::pb_op1(PBO_EXPR_EXTRACT, 8, jquals)?;
                let cql = super::pb_q1(PBQ_QUERY_LISTS, copy);
                let mut sn = SiftPbLeafArgs::default();
                sn.u[0] = 3; // FromExpr.quals = expr
                sn.p[0] = cql.p[6];
                sn.p[1] = ex.p[0];
                pb_q(PBQ_NODE_SET_PTR, &mut sn);
            }
        }
    }
    let qi = super::pb_q1(PBQ_QUERY_INFO, q);
    let rtable = qi.p[0];
    for idx in 0..list_len(rtable) {
        let rte = list_nth(rtable, idx);
        let rti = super::pb_q1(PBQ_RTE_INFO, rte);
        let is_cand = (rti.u[0] == RTE_CTE && (rti.u[2] & 4) == 0)
            || (rti.u[0] == RTE_SUBQUERY && !rti.p[2].is_null());
        if !is_cand {
            continue;
        }
        let rv = super::pb_op3(PBO_CTE_PG, 19, q, rte, outer_queries.cast_mut())?;
        if rv.u[0] == 0 {
            continue;
        }
        if copy.is_null() {
            copy = pg_copy_object(q)?;
        }
        let mut rep = SiftPbLeafArgs::default();
        rep.u[0] = 20; // replace rtable[idx] with RTE_VALUES(vlists)
        rep.p[0] = copy;
        rep.p[1] = rte;
        rep.p[2] = rv.p[0];
        rep.i[0] = idx as i64;
        pb_op(PBO_CTE_PG, &mut rep)?;
    }
    Ok(if !copy.is_null() { copy } else { q })
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_CTE_RUNS_AGG_SCAN => super::set_b(a, cte_runs_agg_scan_rs(a.p[0])),
        PB_CALL_CTE_PLAN_QUERY => super::set_p(a, cte_plan_query_rs(PlannerParams::from_args(a))),
        PB_CALL_CTE_PLAN_PLAIN_IN => super::set_p(
            a,
            cte_plan_plain_in_rs(
                PlannerParams::from_args(a),
                a.p[3],
                a.p[4].cast(),
                a.p[5],
                a.p[6],
                (a.u[0] & 1) != 0,
                (a.u[0] & 2) != 0,
            ),
        ),
        PB_CALL_CTE_PREPARE_VARIANT => {
            a.p[0] = cte_prepare_variant_rs(
                a.p[0],
                a.p[1],
                a.p[2],
                (a.u[0] & 1) != 0,
                (a.u[0] & 2) != 0,
                a.p[3],
                a.p[4].cast(),
            )?;
            Ok(())
        }
        PB_CALL_CTE_RESOLVE_VALUES => {
            a.p[0] = resolve_values_rtes_rs(a.p[0], a.p[1])?;
            Ok(())
        }
        _ => dispatch_alt(op, a),
    }
}
