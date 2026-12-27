//! Replaces `src/host_pg/plan_bridge_cte.c` (sections 1, 2-core, 3):
//! CTE inline marking, copy-cap accounting, fence planning, plain planning,
//! CTE variant preparation, and CTE VALUES resolution.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;
use sift_planner::{cte_alt_agg_ok, cte_alt_order_ok};

use super::refuse::{arms_restore_rs, arms_save_rs};
use super::rules_cte::cte_rewrite_rs;
use super::{
    PB_TAG_FROMEXPR as TAG_FROMEXPR, PB_TAG_JOINEXPR as TAG_JOINEXPR, list_len, list_nth, node_tag,
    pg_copy_object, pg_mcxt_delete, pg_mcxt_switch,
};

use crate::plan::consts::{JOIN_INNER, JOIN_LEFT, RTE_CTE, RTE_SUBQUERY_WORD as RTE_SUBQUERY};
const JOIN_RIGHT: u64 = 3;

#[derive(Copy, Clone, Default, Debug)]
pub struct CteTrial {
    pub cx: *mut sift_abi::HostMemCtx,
    pub stmt: *mut c_void,
    pub saved: *mut c_void,
    pub has_agg: bool,
    pub has_family: bool,
    pub has_scope: bool,
    pub has_par_append: bool,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct PlannerParams {
    pub parse: *mut c_void,
    pub query_string: *const c_void,
    pub cursor_options: i32,
    pub bound_params: *mut c_void,
    pub explain_state: *mut c_void,
}

impl PlannerParams {
    pub(super) fn hybrid_plan(self, query: *mut c_void) -> Result<*mut c_void, SiftError> {
        crate::plan::host::invoke::hybrid_plan(
            ptr::null_mut(),
            backend::p2u(query),
            backend::p2u(self.query_string),
            self.cursor_options as u64,
            backend::p2u(self.bound_params),
        )
        .map(backend::u2p)
    }
}

pub fn cte_runs_agg_scan_rs(stmt: *const c_void) -> Result<bool, SiftError> {
    let mut a = backend::cte_gsets::WalkStatement {
        statement: stmt.cast_mut(),
        ..Default::default()
    };
    a.execute()?;
    Ok(a.found != 0)
}

pub fn trial_refresh(t: &mut CteTrial, stmt: *mut c_void) -> Result<(), SiftError> {
    t.stmt = stmt;
    if stmt.is_null() {
        t.has_agg = false;
        t.has_family = false;
        t.has_scope = false;
        t.has_par_append = false;
        return Ok(());
    }
    let mut a = backend::cte_gsets::StatementFlags {
        statement: stmt,
        ..Default::default()
    };
    a.execute()?;
    t.has_agg = (a.flags & 1) != 0;
    t.has_family = (a.flags & 2) != 0;
    t.has_scope = (a.flags & 4) != 0;
    t.has_par_append = (a.flags & 8) != 0;
    Ok(())
}

pub fn stmt_total_cost(stmt: *const c_void) -> f64 {
    if stmt.is_null() {
        return 0.0;
    }
    let psi = query::tail::pstmt_info(stmt.cast_mut());
    if psi.plan.is_null() {
        return 0.0;
    }
    let pi = query::tail::plan_info(psi.plan);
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

pub fn cte_plan_query_rs(pp: PlannerParams) -> Result<*mut c_void, SiftError> {
    let mut a = backend::cte_gsets::CopyReader::default();

    a.query = pp.parse;
    a.query_string = pp.query_string.cast_mut();
    a.params = pp.bound_params;
    a.explain_state = pp.explain_state as usize as u64;
    a.cursor_options = pp.cursor_options as i64;
    a.execute()?;
    Ok(a.query)
}

pub fn plan_postgres_rs(pp: PlannerParams) -> Result<*mut c_void, SiftError> {
    backend::cte_gsets::MoveReaders { query: pp.parse }.execute()?;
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
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut ca = backend::cte_gsets::NamedContext::default();

    ca.parent = caller;
    ca.name = name.as_ptr().cast_mut().cast();
    ca.length = name.len() as u64;
    ca.execute()?;
    let cx = ca.parent;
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
    Ok((res?, cx.cast()))
}

pub fn cte_inline_ctes_rs(
    q: *mut c_void,
    w: *mut c_void,
    scope_only: bool,
    mark_dimensions: bool,
) -> Result<(), SiftError> {
    super::cte_inline::cte_inline_ctes_impl(q, w, scope_only, mark_dimensions)
}

pub fn mark_cte_cb(
    q: *mut c_void,
    cte: *mut c_void,
    read: *mut c_void,
    w: *mut c_void,
) -> Result<(), SiftError> {
    super::cte_inline::mark_cte_impl(q, cte, read, w)
}

pub fn plan_scope_keys_inline(pp: PlannerParams, w: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
        walk: w,
        ..Default::default()
    };
    wi.execute()?;
    if wi.skipped == 0 {
        return cte_plan_query_rs(pp);
    }
    let keys = pg_copy_object(pp.parse)?;
    let mut kw_a = backend::cte_gsets::cte_dependencies::NewWalk { walk: w };
    kw_a.execute()?;
    cte_inline_ctes_rs(keys, kw_a.walk, true, false)?;
    let saved = arms_save_rs();
    let stmt = cte_plan_query_rs(PlannerParams { parse: keys, ..pp })?;
    if cte_runs_agg_scan_rs(stmt)? {
        return Ok(stmt);
    }
    arms_restore_rs(saved, None, 0, stmt_total_cost(stmt), 0.0)?;
    cte_plan_query_rs(pp)
}

#[allow(clippy::too_many_arguments)]
pub fn plan_with_fences(
    pp: PlannerParams,
    alt_orig: *mut c_void,
    fences: *const c_void,
    w: *mut c_void,
    rewrites: &mut (bool, bool, bool, bool, bool),
    trial: &mut CteTrial,
    caller: *mut sift_abi::HostMemCtx,
    plain_cost: f64,
    save_arms: bool,
) -> Result<(), SiftError> {
    let n = list_len(fences);
    if save_arms {
        trial.saved = arms_save_rs();
    }
    let _ = pg_mcxt_switch(trial.cx)?;
    let res = (|| -> Result<*mut c_void, SiftError> {
        let mut rewritten = backend::cte_gsets::cte_dependencies::plan_readers(pp, pp.parse, w)?;

        for pass in 0..2 {
            if fences.is_null() {
                break;
            }
            let mut hit = backend::cte_gsets::cte_dependencies::DeferredHit::default();

            hit.query = rewritten;
            hit.count = n as i64;
            hit.execute()?;
            if hit.query.is_null() {
                break;
            }
            let partial = pass == 0 && (hit.count as i32) < n;
            if !trial.saved.is_null() {
                trial_reset_arms(trial, stmt_total_cost(rewritten), plain_cost)?;
            }
            let mut wr = backend::cte_gsets::cte_dependencies::DeferredWrap::default();

            wr.query = fences.cast_mut();
            wr.walk = hit.query;
            wr.predicates = alt_orig;
            wr.flags = u64::from(partial);
            wr.execute()?;
            let plan_q = wr.query;

            let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
                walk: w,
                ..Default::default()
            };
            wi.execute()?;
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
        Ok(rewritten)
    })();
    let _ = pg_mcxt_switch(caller);
    let rewritten = res?;
    trial_refresh(trial, rewritten)
}

pub fn prepare_fences(
    alt: *mut c_void,
    w: *mut c_void,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut a = backend::cte_gsets::cte_dependencies::DeferredFences {
        query: alt,
        walk: w,
    };
    a.execute()?;
    Ok((a.query, a.walk))
}

pub fn alternative_order_ok(
    w: *mut c_void,
    plain: *const c_void,
    trial: &CteTrial,
) -> Result<bool, SiftError> {
    let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
        walk: w,
        ..Default::default()
    };
    wi.execute()?;
    let serial_append = (wi.flags & 2) != 0;
    let full_join_order = (wi.flags & 4) != 0;
    let bounded_u = (wi.flags & 8) != 0;
    let hoisted = wi.hits as i32;
    let same_order = if full_join_order && hoisted == 0 && !bounded_u {
        let mut so = backend::cte_gsets::cte_dependencies::JoinOrder {
            root: plain.cast_mut(),
            left: trial.stmt,
            right: w,
            ..Default::default()
        };
        so.execute()?;
        so.equal != 0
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
    w: *mut c_void,
    left_partials: bool,
    plain: &CteTrial,
    trial: &CteTrial,
) -> Result<bool, SiftError> {
    let mut wi = backend::cte_gsets::cte_dependencies::WalkFlags {
        walk: w,
        ..Default::default()
    };
    wi.execute()?;
    let union_collapsed = (wi.flags & 1) != 0;
    let safe = if trial.has_agg {
        let mut sa = backend::cte_gsets::cte_dependencies::UnionSafe::default();

        sa.query = trial.stmt;
        sa.walk = w;
        sa.flags = 0;
        sa.execute()?;
        sa.safe != 0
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
pub fn cte_plan_plain_in_rs(
    pp: PlannerParams,
    caller: *mut sift_abi::HostMemCtx,
    plain_cx: *mut *mut sift_abi::HostMemCtx,
    w: *mut c_void,
    postgres: *mut c_void,
    scope_inline: bool,
    isolate: bool,
) -> Result<*mut c_void, SiftError> {
    if isolate {
        let mut ca = backend::cte_gsets::NamedContext::default();

        ca.parent = caller;
        let name = "sift plain plan";
        ca.name = name.as_ptr().cast_mut().cast();
        ca.length = name.len() as u64;
        ca.execute()?;
        // SAFETY: caller provides writable `plain_cx`.
        unsafe { *plain_cx = ca.parent };
        let _ = pg_mcxt_switch(ca.parent)?;
    }
    let res = (|| -> Result<*mut c_void, SiftError> {
        if !postgres.is_null() {
            let pg_q = pg_copy_object(postgres)?;
            backend::cte_gsets::cte_dependencies::TagInputs {
                query: pg_q,
                walk: w,
            }
            .execute()?;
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

pub fn cte_prepare_variant_rs(
    parse: *const c_void,
    caller: *mut sift_abi::HostMemCtx,
    cx_name: *const c_void,
    has_cte: bool,
    mark_dimensions: bool,
    w: *mut c_void,
    cx_out: *mut *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    let mut ca = backend::cte_gsets::cte_dependencies::ReaderContext {
        parent: caller,
        name: cx_name.cast_mut(),
    };
    ca.execute()?;
    let cx = ca.parent;
    // SAFETY: caller provides writable `cx_out`.
    unsafe { *cx_out = cx };
    let _ = pg_mcxt_switch(cx)?;
    let q = pg_copy_object(parse)?;
    if has_cte {
        backend::cte_gsets::cte_dependencies::PrepareFilters { query: q, walk: w }.execute()?;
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
        let mi = query::node_fields::from_expr(n.cast_mut());
        for i in 0..list_len(mi.from) {
            collect_inner_join_quals(list_nth(mi.from, i), quals)?;
        }
        if !mi.quals.is_null() {
            let ex = pg_leaf::ast_ands_implicit(mi.quals)?;
            *quals = pg_leaf::concat(*quals, ex)?;
        }
    } else if tag == TAG_JOINEXPR {
        let mi = query::node_fields::join_expr(n.cast_mut());
        if mi.kind == JOIN_INNER {
            collect_inner_join_quals(mi.left, quals)?;
            collect_inner_join_quals(mi.right, quals)?;
            if !mi.quals.is_null() {
                let ex = pg_leaf::ast_ands_implicit(mi.quals)?;
                *quals = pg_leaf::concat(*quals, ex)?;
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
    q: *mut c_void,
    outer_queries: *const c_void,
) -> Result<*mut c_void, SiftError> {
    if q.is_null() {
        return Ok(q);
    }
    let mut copy: *mut c_void = ptr::null_mut();
    let ql = query::query_lists(q);
    if !ql.jointree.is_null() {
        let fi = query::node_fields::from_expr(ql.jointree);
        let mut has_join = false;
        for i in 0..list_len(fi.from) {
            if node_tag(list_nth(fi.from, i)) == TAG_JOINEXPR {
                has_join = true;
                break;
            }
        }
        if has_join {
            let mut jquals = ptr::null_mut();
            collect_inner_join_quals(ql.jointree, &mut jquals)?;
            if !jquals.is_null() {
                copy = pg_copy_object(q)?;
                let ex = pg_leaf::ast_ands_explicit(jquals)?;
                let cql = query::query_lists(copy);
                query::node_fields::set_quals(cql.jointree, ex);
            }
        }
    }
    let qi = query::query_info(q);
    let rtable = qi.rtable;
    for idx in 0..list_len(rtable.cast()) {
        let rte = list_nth(rtable.cast(), idx);
        let rti = query::rte_info(rte);
        let is_cand = (rti.kind == RTE_CTE && (rti.flags & 4) == 0)
            || (rti.kind == RTE_SUBQUERY && !rti.subquery.is_null());
        if !is_cand {
            continue;
        }
        let mut rv = backend::cte_gsets::cte_dependencies::ValuesRows {
            root: q,
            relation: rte,
            values: outer_queries.cast_mut(),
            ..Default::default()
        };
        rv.execute()?;
        if rv.resolved == 0 {
            continue;
        }
        if copy.is_null() {
            copy = pg_copy_object(q)?;
        }
        let mut rep = backend::cte_gsets::cte_dependencies::ValuesRelation::default();

        rep.copy = copy;
        rep.relation = rte;
        rep.values = rv.root;
        rep.index = idx as i64;
        rep.execute()?;
    }
    Ok(if !copy.is_null() { copy } else { q })
}
