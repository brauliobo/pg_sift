use super::backend;
use super::backend::query;
use super::refuse::{arms_restore_rs, arms_save_rs};
use super::rules_cte::cte_rewrite_rs;
use super::{
    PB_TAG_FROMEXPR as TAG_FROMEXPR, PB_TAG_JOINEXPR as TAG_JOINEXPR, list_len, node_tag,
    pg_copy_object, pg_mcxt_delete,
};
use crate::plan::consts::{JOIN_INNER, JOIN_LEFT, RTE_CTE, RTE_SUBQUERY_WORD as RTE_SUBQUERY};
use crate::plan::host::{invoke, pg};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_planner::{cte_alt_agg_ok, cte_alt_order_ok};
const JOIN_RIGHT: u64 = 3;
#[derive(Copy, Clone, Default, Debug)]
pub struct CteTrial {
    pub cx: *mut sift_abi::HostMemCtx,
    pub stmt: *mut sift_abi::PgNode,
    pub saved: *mut sift_abi::PgNode,
    pub has_agg: bool,
    pub has_family: bool,
    pub has_scope: bool,
    pub has_par_append: bool,
}
#[derive(Copy, Clone, Default, Debug)]
pub struct PlannerParams {
    pub parse: *mut sift_abi::PgNode,
    pub query_string: *const sift_abi::PgNode,
    pub cursor_options: i32,
    pub bound_params: *mut sift_abi::PgNode,
    pub explain_state: *mut sift_abi::PgNode,
}
impl PlannerParams {
    pub(super) fn hybrid_plan(
        self,
        query: *mut sift_abi::PgNode,
    ) -> Result<*mut sift_abi::PgNode, SiftError> {
        invoke::hybrid_plan(
            ptr::null_mut(),
            query,
            self.query_string.cast_mut(),
            self.cursor_options as u64,
            self.bound_params,
        )
        .map(backend::u2p)
    }
}
pub fn cte_runs_agg_scan_rs(stmt: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    backend::cte_gsets::walk_statement(stmt.cast_mut())
}
pub fn trial_refresh(t: &mut CteTrial, stmt: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    t.stmt = stmt;
    if stmt.is_null() {
        t.has_agg = false;
        t.has_family = false;
        t.has_scope = false;
        t.has_par_append = false;
        return Ok(());
    }
    let flags = backend::cte_gsets::statement_flags(stmt)?;
    t.has_agg = (flags & 1) != 0;
    t.has_family = (flags & 2) != 0;
    t.has_scope = (flags & 4) != 0;
    t.has_par_append = (flags & 8) != 0;
    Ok(())
}
pub fn stmt_total_cost(stmt: *const sift_abi::PgNode) -> f64 {
    if stmt.is_null() {
        return 0.0;
    }
    let psi = query::tail::pstmt_info(stmt);
    if psi.plan.is_null() {
        return 0.0;
    }
    let pi = query::tail::plan_info(psi.plan.cast_const());
    pi.total
}
pub fn trial_reset_arms(
    t: &mut CteTrial,
    scan_cost: f64,
    normal_cost: f64,
) -> Result<(), SiftError> {
    arms_restore_rs(t.saved, None, 0, scan_cost, normal_cost)?;
    t.saved = arms_save_rs();
    Ok(())
}
pub fn trial_discard(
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
pub fn cte_plan_query_rs(pp: PlannerParams) -> Result<*mut sift_abi::PgNode, SiftError> {
    backend::cte_gsets::copy_reader(pp)
}
pub fn plan_postgres_rs(pp: PlannerParams) -> Result<*mut sift_abi::PgNode, SiftError> {
    backend::cte_gsets::move_readers(pp.parse)?;
    query::without_agg(true);
    let res = cte_plan_query_rs(pp);
    query::without_agg(false);
    res
}
pub fn plan_in_cx(
    pp: PlannerParams,
    caller: *mut sift_abi::HostMemCtx,
    name: &str,
    postgres_only: bool,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let cx = backend::cte_gsets::named_context(caller, name)?;
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let q = pg_copy_object(pp.parse)?;
    let qpp = PlannerParams { parse: q, ..pp };
    let res = if postgres_only {
        plan_postgres_rs(qpp)?
    } else {
        cte_plan_query_rs(qpp)?
    };
    Ok((res, cx.cast()))
}
pub use super::cte_inline::{
    cte_inline_ctes_impl as cte_inline_ctes_rs, mark_cte_impl as mark_cte_cb,
};
pub fn plan_scope_keys_inline(
    pp: PlannerParams,
    w: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    if wi.skipped == 0 {
        return cte_plan_query_rs(pp);
    }
    let keys = pg_copy_object(pp.parse)?;
    let kw = backend::cte_gsets::cte_dependencies::new_walk(w)?;
    cte_inline_ctes_rs(keys, kw, true, false)?;
    let saved = arms_save_rs();
    let stmt = cte_plan_query_rs(PlannerParams { parse: keys, ..pp })?;
    if cte_runs_agg_scan_rs(stmt)? {
        return Ok(stmt);
    }
    arms_restore_rs(saved, None, 0, stmt_total_cost(stmt), 0.0)?;
    cte_plan_query_rs(pp)
}
pub fn plan_with_fences(
    pp: PlannerParams,
    alt_orig: *mut sift_abi::PgNode,
    fences: *const sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    rewrites: &mut (bool, bool, bool, bool, bool),
    trial: &mut CteTrial,
    _caller: *mut sift_abi::HostMemCtx,
    plain_cost: f64,
    save_arms: bool,
) -> Result<(), SiftError> {
    let n = list_len(fences);
    if save_arms {
        trial.saved = arms_save_rs();
    }
    let rewritten = {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(trial.cx) };
        let mut rewritten = backend::cte_gsets::cte_dependencies::plan_readers(pp, pp.parse, w)?;
        for pass in 0..2 {
            if fences.is_null() {
                break;
            }
            let (hit_q, hit_n) = backend::cte_gsets::cte_dependencies::deferred_hit(rewritten, n)?;
            if hit_q.is_null() {
                break;
            }
            let partial = pass == 0 && hit_n < n;
            if !trial.saved.is_null() {
                trial_reset_arms(trial, stmt_total_cost(rewritten), plain_cost)?;
            }
            let plan_q = backend::cte_gsets::cte_dependencies::deferred_wrap(
                fences.cast_mut(),
                hit_q,
                alt_orig,
                partial,
            )?;
            let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
            *rewrites = cte_rewrite_rs(
                plan_q,
                wi.fences as i32,
                wi.skipped as i32,
                (wi.flags & 1) != 0,
            )?;
            rewritten = backend::cte_gsets::cte_dependencies::plan_readers(pp, plan_q, w)?;
            if !partial {
                break;
            }
        }
        rewritten
    };
    trial_refresh(trial, rewritten)
}
pub fn prepare_fences(
    alt: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    backend::cte_gsets::cte_dependencies::deferred_fences(alt, w)
}
pub fn alternative_order_ok(
    w: *mut sift_abi::PgNode,
    plain: *const sift_abi::PgNode,
    trial: &CteTrial,
) -> Result<bool, SiftError> {
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    let serial_append = (wi.flags & 2) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let bounded_u = (wi.flags & 8) != 0;
    let hoisted = wi.hits as i32;
    let same_order = if full_join_order && hoisted == 0 && !bounded_u {
        backend::cte_gsets::cte_dependencies::join_order(plain.cast_mut(), trial.stmt, w)?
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
pub fn alt_agg_ok(
    w: *mut sift_abi::PgNode,
    left_partials: bool,
    plain: &CteTrial,
    trial: &CteTrial,
) -> Result<bool, SiftError> {
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    let union_collapsed = (wi.flags & 1) != 0;
    let safe =
        trial.has_agg && backend::cte_gsets::cte_dependencies::union_safe(trial.stmt, w, false);
    Ok(cte_alt_agg_ok(
        trial.has_agg,
        safe,
        union_collapsed,
        left_partials,
        trial.has_family,
        plain.has_family,
    ))
}
pub fn cte_plan_plain_in_rs(
    pp: PlannerParams,
    caller: *mut sift_abi::HostMemCtx,
    plain_cx: *mut *mut sift_abi::HostMemCtx,
    w: *mut sift_abi::PgNode,
    postgres: *mut sift_abi::PgNode,
    scope_inline: bool,
    isolate: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let _mcxt = if isolate {
        let cx = backend::cte_gsets::named_context(caller, "sift plain plan")?;
        unsafe { *plain_cx = cx };
        Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) })
    } else {
        None
    };
    if !postgres.is_null() {
        let pg_q = pg_copy_object(postgres)?;
        backend::cte_gsets::cte_dependencies::tag_inputs(pg_q, w)?;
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
}
pub(crate) fn cte_prepare_variant_guard(
    parse: *const sift_abi::PgNode,
    caller: *mut sift_abi::HostMemCtx,
    cx_name: *const sift_abi::PgNode,
    has_cte: bool,
    mark_dimensions: bool,
    w: *mut sift_abi::PgNode,
    cx_out: *mut *mut sift_abi::HostMemCtx,
) -> Result<(*mut sift_abi::PgNode, sift_pg_base::pg::PgMcxtGuard), SiftError> {
    let cx = backend::cte_gsets::cte_dependencies::reader_context(caller, cx_name)?;
    unsafe { *cx_out = cx };
    let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let q = pg_copy_object(parse)?;
    if has_cte {
        backend::cte_gsets::cte_dependencies::prepare_filters(q, w)?;
        cte_inline_ctes_rs(q, w, false, mark_dimensions)?;
    }
    Ok((q, guard))
}
pub fn cte_prepare_variant_rs(
    parse: *const sift_abi::PgNode,
    caller: *mut sift_abi::HostMemCtx,
    cx_name: *const sift_abi::PgNode,
    has_cte: bool,
    mark_dimensions: bool,
    w: *mut sift_abi::PgNode,
    cx_out: *mut *mut sift_abi::HostMemCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (q, guard) =
        cte_prepare_variant_guard(parse, caller, cx_name, has_cte, mark_dimensions, w, cx_out)?;
    core::mem::forget(guard);
    Ok(q)
}
fn collect_inner_join_quals(
    n: *const sift_abi::PgNode,
    quals: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let tag = node_tag(n);
    if tag == TAG_FROMEXPR {
        let mi = query::node_fields::from_expr(n.cast_mut());
        for item in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((mi.from).cast()) }
        {
            collect_inner_join_quals(item, quals)?;
        }
        if !mi.quals.is_null() {
            let ex = pg::ast_ands_implicit(mi.quals)?;
            *quals = pg::concat(*quals, ex)?;
        }
    } else if tag == TAG_JOINEXPR {
        let mi = query::node_fields::join_expr(n.cast_mut());
        if mi.kind == JOIN_INNER {
            collect_inner_join_quals(mi.left, quals)?;
            collect_inner_join_quals(mi.right, quals)?;
            if !mi.quals.is_null() {
                let ex = pg::ast_ands_implicit(mi.quals)?;
                *quals = pg::concat(*quals, ex)?;
            }
        } else if mi.kind == JOIN_LEFT {
            collect_inner_join_quals(mi.left, quals)?;
        } else if mi.kind == JOIN_RIGHT {
            collect_inner_join_quals(mi.right, quals)?;
        }
    }
    Ok(())
}
pub(super) fn resolve_values_rtes_rs(
    q: *mut sift_abi::PgNode,
    outer_queries: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if q.is_null() {
        return Ok(q);
    }
    let mut copy: *mut sift_abi::PgNode = ptr::null_mut();
    let ql = query::query_lists(q);
    if !ql.jointree.is_null() {
        let fi = query::node_fields::from_expr(ql.jointree);
        let mut has_join = false;
        for item in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((fi.from).cast()) }
        {
            if node_tag(item) == TAG_JOINEXPR {
                has_join = true;
                break;
            }
        }
        if has_join {
            let mut jquals = ptr::null_mut();
            collect_inner_join_quals(ql.jointree, &mut jquals)?;
            if !jquals.is_null() {
                copy = pg_copy_object(q)?;
                let ex = pg::ast_ands_explicit(jquals)?;
                let cql = query::query_lists(copy);
                query::node_fields::set_quals(cql.jointree, ex);
            }
        }
    }
    let qi = query::query_info(q);
    let rtable = qi.rtable;
    for (idx, rte) in unsafe { list_iter_ptr::<sift_abi::PgNode>(rtable.cast()) }.enumerate() {
        let idx = idx as i32;
        let rti = query::rte_info(rte);
        let is_cand = (rti.kind == RTE_CTE && (rti.flags & 4) == 0)
            || (rti.kind == RTE_SUBQUERY && !rti.subquery.is_null());
        if !is_cand {
            continue;
        }
        let Some(vals) =
            backend::cte_gsets::cte_dependencies::values_rows(q, rte, outer_queries.cast_mut())
        else {
            continue;
        };
        if copy.is_null() {
            copy = pg_copy_object(q)?;
        }
        backend::cte_gsets::cte_dependencies::values_relation(copy, rte, vals, idx as i64)?;
    }
    Ok(if !copy.is_null() { copy } else { q })
}
