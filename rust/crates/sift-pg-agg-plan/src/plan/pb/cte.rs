use super::backend;
use super::backend::query;
use super::refuse::{arms_restore_rs, arms_save_rs};
use super::rules_cte::cte_rewrite_rs;
use super::{list_len, pg_copy_object, pg_mcxt_delete};
use crate::plan::host::{invoke, pg};
use core::ffi::CStr;
use core::ptr;
use sift_abi::{HostMemCtx, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
use sift_planner::{cte_alt_agg_ok, cte_alt_order_ok};

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type CxOpt<'a> = Option<PgRef<'a, HostMemCtx>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

#[derive(Copy, Clone, Default, Debug)]
pub struct CteTrial<'a> {
    pub cx: CxOpt<'a>,
    pub stmt: NodeOpt<'a>,
    pub saved: NodeOpt<'a>,
    pub has_agg: bool,
    pub has_family: bool,
    pub has_scope: bool,
    pub has_par_append: bool,
}
#[derive(Copy, Clone, Default, Debug)]
pub struct PlannerParams<'a> {
    pub parse: NodeOpt<'a>,
    pub query_string: Option<&'a CStr>,
    pub cursor_options: i32,
    pub bound_params: NodeOpt<'a>,
    pub explain_state: NodeOpt<'a>,
}
impl<'a> PlannerParams<'a> {
    pub(super) fn hybrid_plan(self, query: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
        let p = invoke::hybrid_plan(
            ptr::null_mut(),
            ptr_of(query),
            self.query_string.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()),
            self.cursor_options as u64,
            ptr_of(self.bound_params),
        )
        .map(backend::u2p)?;
        // SAFETY: `p` is null or a live `PlannedStmt` returned by the planner hook.
        Ok(unsafe { PgRef::from_raw(p) })
    }
}
pub fn cte_runs_agg_scan_rs(stmt: NodeOpt<'_>) -> Result<bool, SiftError> {
    backend::cte_gsets::walk_statement(stmt)
}
pub fn trial_refresh<'a>(t: &mut CteTrial<'a>, stmt: NodeOpt<'a>) -> Result<(), SiftError> {
    t.stmt = stmt;
    if stmt.is_none() {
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
pub fn stmt_total_cost(stmt: NodeOpt<'_>) -> f64 {
    let Some(stmt) = stmt else {
        return 0.0;
    };
    let psi = query::tail::pstmt_info(stmt.as_ptr().cast_const());
    if psi.plan.is_null() {
        return 0.0;
    }
    let pi = query::tail::plan_info(psi.plan.cast_const());
    pi.total
}
pub fn trial_reset_arms(t: &mut CteTrial<'_>, scan_cost: f64, normal_cost: f64) -> Result<(), SiftError> {
    arms_restore_rs(ptr_of(t.saved), None, 0, scan_cost, normal_cost)?;
    // SAFETY: `arms_save_rs` returns a live saved-arms snapshot or null.
    t.saved = unsafe { PgRef::from_raw(arms_save_rs()) };
    Ok(())
}
pub fn trial_discard(
    t: &mut CteTrial<'_>,
    cost_arm: Option<&str>,
    propagate_mask: u32,
    normal_cost: f64,
) -> Result<(), SiftError> {
    if let Some(saved) = t.saved.take() {
        let sc = stmt_total_cost(t.stmt);
        arms_restore_rs(saved.as_ptr(), cost_arm, propagate_mask, sc, normal_cost)?;
    }
    if let Some(cx) = t.cx.take() {
        pg_mcxt_delete(cx.as_ptr())?;
    }
    t.stmt = None;
    Ok(())
}
pub fn cte_plan_query_rs<'a>(pp: PlannerParams<'a>) -> Result<NodeOpt<'a>, SiftError> {
    backend::cte_gsets::copy_reader(pp)
}
pub fn plan_postgres_rs<'a>(pp: PlannerParams<'a>) -> Result<NodeOpt<'a>, SiftError> {
    backend::cte_gsets::move_readers(pp.parse)?;
    query::without_agg(true);
    let res = cte_plan_query_rs(pp);
    query::without_agg(false);
    res
}
pub fn plan_in_cx<'a>(
    pp: PlannerParams<'a>,
    caller: CxOpt<'a>,
    name: &str,
    postgres_only: bool,
) -> Result<(NodeOpt<'a>, CxOpt<'a>), SiftError> {
    let cx = backend::cte_gsets::named_context(caller, name)?;
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(cx)) };
    // SAFETY: `pg_copy_object` returns a live copied `Query` in `cx`.
    let q = unsafe { PgRef::from_raw(pg_copy_object(ptr_of(pp.parse))?) };
    let qpp = PlannerParams { parse: q, ..pp };
    let res = if postgres_only { plan_postgres_rs(qpp)? } else { cte_plan_query_rs(qpp)? };
    Ok((res, cx))
}
pub use super::cte_inline::{cte_inline_ctes_impl as cte_inline_ctes_rs, mark_cte_impl as mark_cte_cb};
pub fn plan_scope_keys_inline<'a>(pp: PlannerParams<'a>, w: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    if wi.skipped == 0 {
        return cte_plan_query_rs(pp);
    }
    // SAFETY: `pg_copy_object` returns a live copied `Query`.
    let keys = unsafe { PgRef::from_raw(pg_copy_object(ptr_of(pp.parse))?) };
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
pub fn plan_with_fences<'a>(
    pp: PlannerParams<'a>,
    alt_orig: NodeOpt<'a>,
    fences: NodeOpt<'a>,
    w: NodeOpt<'a>,
    rewrites: &mut (bool, bool, bool, bool, bool),
    trial: &mut CteTrial<'a>,
    _caller: CxOpt<'a>,
    plain_cost: f64,
    save_arms: bool,
) -> Result<(), SiftError> {
    let n = list_len(ptr_of(fences).cast_const());
    if save_arms {
        // SAFETY: `arms_save_rs` returns a live saved-arms snapshot or null.
        trial.saved = unsafe { PgRef::from_raw(arms_save_rs()) };
    }
    let rewritten = {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(trial.cx)) };
        let mut rewritten = backend::cte_gsets::cte_dependencies::plan_readers(pp, pp.parse, w)?;
        for pass in 0..2 {
            if fences.is_none() {
                break;
            }
            let (hit_q, hit_n) = backend::cte_gsets::cte_dependencies::deferred_hit(rewritten, n)?;
            if hit_q.is_none() {
                break;
            }
            let partial = pass == 0 && hit_n < n;
            if trial.saved.is_some() {
                trial_reset_arms(trial, stmt_total_cost(rewritten), plain_cost)?;
            }
            let plan_q = backend::cte_gsets::cte_dependencies::deferred_wrap(fences, hit_q, alt_orig, partial)?;
            let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
            *rewrites = cte_rewrite_rs(ptr_of(plan_q), wi.fences as i32, wi.skipped as i32, (wi.flags & 1) != 0)?;
            rewritten = backend::cte_gsets::cte_dependencies::plan_readers(pp, plan_q, w)?;
            if !partial {
                break;
            }
        }
        rewritten
    };
    trial_refresh(trial, rewritten)
}
pub fn prepare_fences<'a>(alt: NodeOpt<'a>, w: NodeOpt<'a>) -> Result<(NodeOpt<'a>, NodeOpt<'a>), SiftError> {
    backend::cte_gsets::cte_dependencies::deferred_fences(alt, w)
}
pub fn alternative_order_ok(w: NodeOpt<'_>, plain: NodeOpt<'_>, trial: &CteTrial<'_>) -> Result<bool, SiftError> {
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    let serial_append = (wi.flags & 2) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let bounded_u = (wi.flags & 8) != 0;
    let hoisted = wi.hits as i32;
    let same_order = if full_join_order && hoisted == 0 && !bounded_u {
        backend::cte_gsets::cte_dependencies::join_order(plain, trial.stmt, w, false)?
    } else {
        false
    };
    Ok(cte_alt_order_ok(serial_append, trial.has_par_append, full_join_order, hoisted, bounded_u, same_order))
}
pub fn alt_agg_ok(
    w: NodeOpt<'_>,
    left_partials: bool,
    plain: &CteTrial<'_>,
    trial: &CteTrial<'_>,
) -> Result<bool, SiftError> {
    let wi = backend::cte_gsets::cte_dependencies::walk_flags(w);
    let union_collapsed = (wi.flags & 1) != 0;
    let safe = trial.has_agg && backend::cte_gsets::cte_dependencies::union_safe(trial.stmt, w, false);
    Ok(cte_alt_agg_ok(trial.has_agg, safe, union_collapsed, left_partials, trial.has_family, plain.has_family))
}
pub fn cte_plan_plain_in_rs<'a>(
    pp: PlannerParams<'a>,
    caller: CxOpt<'a>,
    plain_cx: &mut CxOpt<'a>,
    w: NodeOpt<'a>,
    postgres: NodeOpt<'a>,
    scope_inline: bool,
    isolate: bool,
) -> Result<NodeOpt<'a>, SiftError> {
    let _mcxt = if isolate {
        let cx = backend::cte_gsets::named_context(caller, "sift plain plan")?;
        *plain_cx = cx;
        Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(cx)) })
    } else {
        None
    };
    if let Some(postgres) = postgres {
        // SAFETY: `pg_copy_object` returns a live copied `Query`.
        let pg_q = unsafe { PgRef::from_raw(pg_copy_object(postgres.as_ptr())?) };
        backend::cte_gsets::cte_dependencies::tag_inputs(pg_q, w)?;
        plan_postgres_rs(PlannerParams { parse: pg_q, ..pp })
    } else if scope_inline {
        // SAFETY: `pg_copy_object` returns a live copied `Query`.
        let q = if isolate { unsafe { PgRef::from_raw(pg_copy_object(ptr_of(pp.parse))?) } } else { pp.parse };
        plan_scope_keys_inline(PlannerParams { parse: q, ..pp }, w)
    } else {
        // SAFETY: `pg_copy_object` returns a live copied `Query`.
        let q = if isolate { unsafe { PgRef::from_raw(pg_copy_object(ptr_of(pp.parse))?) } } else { pp.parse };
        cte_plan_query_rs(PlannerParams { parse: q, ..pp })
    }
}
pub(crate) fn cte_prepare_variant_guard<'a>(
    parse: NodeOpt<'a>,
    caller: CxOpt<'a>,
    cx_name: &CStr,
    has_cte: bool,
    mark_dimensions: bool,
    w: NodeOpt<'a>,
    cx_out: &mut CxOpt<'a>,
) -> Result<(NodeOpt<'a>, sift_pg_base::pg::PgMcxtGuard), SiftError> {
    let cx = backend::cte_gsets::cte_dependencies::reader_context(caller, cx_name)?;
    *cx_out = cx;
    let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(cx)) };
    // SAFETY: `pg_copy_object` returns a live copied `Query` in `cx`.
    let q = unsafe { PgRef::from_raw(pg_copy_object(ptr_of(parse))?) };
    if has_cte {
        backend::cte_gsets::cte_dependencies::prepare_filters(q, w)?;
        cte_inline_ctes_rs(q, w, false, mark_dimensions)?;
    }
    Ok((q, guard))
}
fn collect_inner_join_quals<'a>(n: Option<PgRef<'a, sys::Node>>, quals: &mut NodeOpt<'a>) -> Result<(), SiftError> {
    let Some(n) = n else {
        return Ok(());
    };
    if let Some(fe) = n.cast::<sys::FromExpr>() {
        for item in fe.fromlist().iter().flatten() {
            collect_inner_join_quals(Some(item), quals)?;
        }
        if let Some(q) = fe.quals() {
            let ex = pg::ast_ands_implicit(q.as_ptr().cast())?;
            // SAFETY: `pg::concat` returns NIL or a live PG list.
            *quals = unsafe { PgRef::from_raw(pg::concat(ptr_of(*quals), ex)?) };
        }
    } else if let Some(je) = n.cast::<sys::JoinExpr>() {
        match je.jointype() {
            sys::JoinType::JOIN_INNER => {
                collect_inner_join_quals(je.larg(), quals)?;
                collect_inner_join_quals(je.rarg(), quals)?;
                if let Some(q) = je.quals() {
                    let ex = pg::ast_ands_implicit(q.as_ptr().cast())?;
                    // SAFETY: `pg::concat` returns NIL or a live PG list.
                    *quals = unsafe { PgRef::from_raw(pg::concat(ptr_of(*quals), ex)?) };
                }
            }
            sys::JoinType::JOIN_LEFT => collect_inner_join_quals(je.larg(), quals)?,
            sys::JoinType::JOIN_RIGHT => collect_inner_join_quals(je.rarg(), quals)?,
            _ => {}
        }
    }
    Ok(())
}
pub(super) fn resolve_values_rtes_rs<'a>(
    q: Option<PgRef<'a, sys::Query>>,
    outer_queries: PgListRef<'a, sys::Node>,
) -> Result<Option<PgRef<'a, sys::Query>>, SiftError> {
    let Some(q) = q else {
        return Ok(None);
    };
    let mut copy: Option<PgRef<'a, sys::Query>> = None;
    if let Some(jt) = q.jointree() {
        let has_join = jt.fromlist().of::<sys::JoinExpr>().next().is_some();
        if has_join {
            let mut jquals = None;
            collect_inner_join_quals(Some(jt.node()), &mut jquals)?;
            if let Some(jq) = jquals {
                // SAFETY: `pg_copy_object` returns a live copied `Query`.
                let c: Option<PgRef<'a, sys::Query>> =
                    unsafe { PgRef::from_raw(pg_copy_object(q.as_ptr().cast())?.cast()) };
                let ex = pg::ast_ands_explicit(jq.as_ptr())?;
                if let Some(cjt) = c.and_then(|c| c.jointree()) {
                    query::node_fields::set_quals(cjt.as_ptr().cast(), ex);
                }
                copy = c;
            }
        }
    }
    // SAFETY: `q` is a live `Query` node.
    let q_node = unsafe { PgRef::from_raw(q.as_ptr().cast()) };
    for (idx, rte) in q.rtable().of::<sys::RangeTblEntry>().enumerate() {
        let is_cand = (rte.rtekind() == sys::RTEKind::RTE_CTE && !rte.self_reference())
            || (rte.rtekind() == sys::RTEKind::RTE_SUBQUERY && rte.subquery().is_some());
        if !is_cand {
            continue;
        }
        // SAFETY: `rte` is a live `RangeTblEntry`.
        let rte_node = unsafe { PgRef::from_raw(rte.as_ptr().cast()) };
        let Some(vals) = backend::cte_gsets::cte_dependencies::values_rows(q_node, rte_node, outer_queries) else {
            continue;
        };
        if copy.is_none() {
            // SAFETY: `pg_copy_object` returns a live copied `Query`.
            copy = unsafe { PgRef::from_raw(pg_copy_object(q.as_ptr().cast())?.cast()) };
        }
        // SAFETY: `copy` is a live copied `Query`.
        let copy_node = unsafe { PgRef::from_raw(ptr_of(copy).cast()) };
        backend::cte_gsets::cte_dependencies::values_relation(copy_node, rte_node, Some(vals), idx as i64)?;
    }
    Ok(copy.or(Some(q)))
}
