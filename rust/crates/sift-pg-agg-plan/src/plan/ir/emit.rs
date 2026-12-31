use crate::hooks::{pg_mcxt_delete, sift_json_build_object_calls};
use crate::ile::keys_src::rel_scannable_impl;
use crate::ile::safety::agg_query_reads_rls;
use crate::plan::bridge::ast_helpers::sift_agg_query_has_or;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{agg_gucs, cur_mcxt};
pub use crate::plan::consts::{CMD_SELECT, CMD_UTILITY, RTE_RELATION_WORD as RTE_RELATION};
use crate::plan::cte::exports::{
    sift_cte_plan_has_repeated_lateral_work, sift_cte_probe_once_begin, sift_cte_probe_once_end,
};
use crate::plan::join::pg::u64_p;
use crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as pg_sys;
pub const SIFT_RANK_MIN_ROWS: f64 = 1024.0;
pub const RANK_MAX_KEYS: c_int = 8;
/// Mirror of `ScanMemo` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanMemo {
    pub ctes: *mut sift_abi::PgNode,
    pub rels: *mut sift_abi::PgNode,
    pub names: *mut sift_abi::PgNode,
    pub with_queries: *mut sift_abi::PgNode,
}
impl Default for CScanMemo {
    fn default() -> Self {
        Self { ctes: ptr::null_mut(), rels: ptr::null_mut(), names: ptr::null_mut(), with_queries: ptr::null_mut() }
    }
}
/// Mirror of `ScanDiscovery` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanDiscovery {
    pub memo: *mut CScanMemo,
    pub scannable: bool,
    pub has_cte: bool,
    pub _pad: [u8; 6],
}
/// Mirror of `CteWalk` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCteWalk {
    pub top: *mut sift_abi::PgNode,
    pub memo: *mut CScanMemo,
    pub proof_cx: *mut sift_abi::HostMemCtx,
    pub folded_cache: *mut sift_abi::PgNode,
    pub safe_queries: *mut sift_abi::PgNode,
    pub hoist_reads: *mut sift_abi::PgNode,
    pub keep_materialized: *mut sift_abi::PgNode,
    pub fence_rtes: *mut sift_abi::PgNode,
    pub deferred_fence_rtes: *mut sift_abi::PgNode,
    pub scope_dimensions: bool,
    pub plain_dimension: bool,
    pub scope_only: bool,
    pub _pad0: u8,
    pub found: c_int,
    pub scope_keys: c_int,
    pub hoisted: c_int,
    pub serial_append_needed: bool,
    pub full_join_order_needed: bool,
    pub union_collapsed: bool,
    pub union_exact_bounded: bool,
    pub materialized_agg: bool,
    pub share_lateral: bool,
    pub materialized_lateral: bool,
    pub lateral_share_eligible: bool,
    pub shared_lateral_names: *mut sift_abi::PgNode,
    pub join_origins: *const sift_abi::PgNode,
    pub union_raising_rels: *mut sift_abi::PgNode,
}
impl CCteWalk {
    fn with_memo(memo: *mut CScanMemo) -> Self {
        let mut w: Self = FromZeros::new_zeroed();
        w.memo = memo;
        w
    }
}
/* ---- 1. Top-level CTE / Statement Planner ---- */
pub fn cte_plan_query_op(
    pctx: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = 0;
    planner::call_host(|e| unsafe { planner::sift_pg_plan_cte_plan_root(pctx, q.cast(), &raw mut out, e) })?;
    Ok(crate::pg::node_ptr(out))
}
pub fn cte_prepare_variant(
    parse: *mut sift_abi::PgNode,
    caller: *mut sift_abi::PgNode,
    name: &'static core::ffi::CStr,
    has_cte: bool,
    mark_dims: bool,
    w: *mut CCteWalk,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    let (q, _guard) = crate::plan::pb::cte::cte_prepare_variant_guard(
        parse,
        caller.cast(),
        name.as_ptr().cast(),
        has_cte,
        mark_dims,
        w.cast(),
        &raw mut cx,
    )?;
    Ok((q, cx.cast()))
}
pub fn cte_plan_dim_alt(
    pctx: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
    orig: *mut sift_abi::PgNode,
    w: *mut CCteWalk,
    mark_dims: bool,
    cx: *mut sift_abi::PgNode,
    plain: *mut sift_abi::PgNode,
    plain_out: *mut *mut sift_abi::PgNode,
    plain_cx: *mut *mut sift_abi::HostMemCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut v = u64::from(mark_dims);
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_cte_plan_dimension_alternative(
            pctx,
            q.cast(),
            orig,
            w.cast(),
            cx,
            plain,
            plain_out.cast(),
            plain_cx.cast(),
            &raw mut v,
            e,
        )
    })?;
    Ok(crate::pg::node_ptr(v))
}

pub fn plan_kept_dimensions(
    pctx: *mut sift_abi::PgNode,
    parse: *mut sift_abi::PgNode,
    dimensions: *mut sift_abi::PgNode,
    dw: *mut CCteWalk,
    dcx: *mut sift_abi::PgNode,
    caller: *mut sift_abi::PgNode,
    plain_out: *mut *mut sift_abi::PgNode,
    plain_cx: *mut *mut sift_abi::HostMemCtx,
    kept_done: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let (_, agg_scope, _) = agg_gucs();
        let dim = cte_plan_dim_alt(pctx, dimensions, parse, dw, agg_scope, dcx, ptr::null_mut(), plain_out, plain_cx)?;
        if !dim.is_null() {
            return Ok(dim);
        }
        let walker = &*dw;
        let (memo, join_origins) = (walker.memo, walker.join_origins);
        let mut w = CCteWalk::with_memo(memo);
        w.join_origins = join_origins;
        let (kept_q, cx) = cte_prepare_variant(parse, caller, c"sift kept dimensions plan", true, false, &mut w)?;
        let kept = cte_plan_dim_alt(pctx, kept_q, parse, &mut w, false, cx, ptr::null_mut(), plain_out, plain_cx)?;
        if kept.is_null() {
            *kept_done = !w.full_join_order_needed;
        }
        Ok(kept)
    }
}
pub fn single_plain_rel_rte(rtable: PgListRef<'_, pg_sys::Node>) -> Option<(u32, bool)> {
    let rte_group = sift_pg_sys::pg_layout().sift_rte_group;
    let mut only: Option<(u32, bool)> = None;
    for rte in rtable.of::<pg_sys::RangeTblEntry>() {
        if rte.rtekind().0 as i32 == rte_group {
            continue;
        }
        if only.is_some() || rte.rtekind() != pg_sys::RTEKind::RTE_RELATION || rte.lateral() {
            return None;
        }
        only = Some((rte.relid(), !rte.security_quals().is_empty()));
    }
    only
}
pub fn query_has_lateral_rte(rtable: PgListRef<'_, pg_sys::Node>) -> bool {
    rtable.of::<pg_sys::RangeTblEntry>().any(PgRef::lateral)
}
pub fn tlist_has_func_expr(tlist: PgListRef<'_, pg_sys::Node>) -> bool {
    tlist.of::<pg_sys::TargetEntry>().any(|te| {
        te.expr().is_none_or(|e| {
            !matches!(e.tag(), pg_sys::NodeTag::T_Var | pg_sys::NodeTag::T_Const | pg_sys::NodeTag::T_Aggref)
        })
    })
}
pub fn plan_statement_impl(
    mut parse: *mut sift_abi::PgNode,
    pctx: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let Some(q) = PgRef::<pg_sys::Query>::from_raw(parse.cast()) else {
            return cte_plan_query_op(pctx, parse);
        };
        let cmd = u64::from(q.command_type().0);
        let (enable_agg, agg_scope, agg_force) = agg_gucs();
        if !enable_agg || !q.row_marks().is_empty() || q.has_modifying_cte() || cmd == CMD_UTILITY {
            return cte_plan_query_op(pctx, parse);
        }
        let _rls_scope = crate::ile::safety::RlsPlanScope::enter();
        let is_flat = q.cte_list().is_empty()
            && !q.has_sub_links()
            && !q.has_window_funcs()
            && q.grouping_sets().is_empty()
            && q.distinct_clause().is_empty()
            && q.having_qual().is_none()
            && q.set_operations().is_none()
            && !q.has_row_security();
        if cmd == CMD_SELECT && is_flat {
            let rtable = q.rtable();
            let tlist = q.target_list();
            if let Some((relid, has_sec)) = single_plain_rel_rte(rtable) {
                if !has_sec {
                    let mut may_factor = false;
                    if q.has_aggs() {
                        'outer: for te in tlist.of::<pg_sys::TargetEntry>() {
                            let Some(expr) = te.expr() else {
                                may_factor = true;
                                break;
                            };
                            if let Some(agg) = expr.cast::<pg_sys::Aggref>() {
                                if !agg.aggdistinct().is_empty() {
                                    may_factor = true;
                                    break;
                                }
                                for aarg in agg.args().of::<pg_sys::TargetEntry>() {
                                    if aarg.expr().is_some_and(|e| e.cast::<pg_sys::OpExpr>().is_some()) {
                                        may_factor = true;
                                        break 'outer;
                                    }
                                }
                            } else if !matches!(expr.tag(), pg_sys::NodeTag::T_Var | pg_sys::NodeTag::T_Const) {
                                may_factor = true;
                                break;
                            }
                        }
                    }
                    if !may_factor {
                        let has_or = sift_agg_query_has_or(parse);
                        let has_func = tlist_has_func_expr(tlist);
                        if (has_or || has_func) && rel_scannable_impl(relid)? {
                            if has_or {
                                planner::pg_try(|| {
                                    crate::plan::tail::key_push::sift_agg_normalize_or_membership(parse.cast())
                                })?;
                            }
                            if has_func && sift_json_build_object_calls(parse.cast()) {
                                planner::json_build_object_swap(q)?;
                            }
                        }
                        return cte_plan_query_op(pctx, parse);
                    }
                }
            }
        }
        let caller = cur_mcxt();
        let mut memo = CScanMemo::default();
        let mut rels_u = 0;
        planner::call_host(|e| planner::sift_pg_plan_cte_scan_memo_table(&raw mut rels_u, e))?;
        memo.rels = crate::pg::node_ptr(rels_u);
        let mut discovery = CScanDiscovery { memo: &mut memo, scannable: false, has_cte: false, _pad: [0; 6] };
        let disc_res =
            planner::call_host(|e| planner::sift_pg_plan_cte_discover_scans(parse, (&raw mut discovery).cast(), e));
        if disc_res.is_err() || !discovery.scannable {
            if let Some(ht) = PgRef::<pg_sys::HTAB>::from_raw(memo.rels.cast()) {
                planner::hash_destroy(ht);
            }
            disc_res?;
            return cte_plan_query_op(pctx, parse);
        }
        let mut w = CCteWalk::with_memo(&mut memo);
        let mut dw = CCteWalk::with_memo(&mut memo);
        let mut probe_once = false;
        let mut plain_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut plain: *mut sift_abi::PgNode = ptr::null_mut();
        let mut best: *mut sift_abi::PgNode = ptr::null_mut();
        let has_sub_links = q.has_sub_links();
        let has_gsets = !q.grouping_sets().is_empty();
        let rtable = q.rtable();
        let run_res = (|| -> Result<(), SiftError> {
            planner::pg_try(|| crate::plan::tail::key_push::sift_agg_normalize_or_membership(parse.cast()))?;
            let has_cte = discovery.has_cte;
            let mut postgres: *mut sift_abi::PgNode = ptr::null_mut();
            if has_cte && cmd == CMD_SELECT {
                let jo = planner::pg_try(|| crate::plan::cte::exports::sift_cte_mark_join_origins(parse))?.cast_const();
                w.join_origins = jo;
                dw.join_origins = jo;
                if !jo.is_null() {
                    postgres = parse;
                    parse = planner::copy_object(PgRef::<pg_sys::Node>::from_raw(parse.cast()).unwrap_or(q.node()))?;
                }
            }
            if cmd == CMD_SELECT {
                if has_cte || has_sub_links || query_has_lateral_rte(rtable) {
                    planner::pg_try(|| crate::plan::cte::exports::sift_agg_drop_unused_laterals(parse))?;
                }
                if has_cte || has_sub_links || has_gsets {
                    planner::pg_try(|| crate::plan::cte::exports::sift_agg_plain_grouping_sets(parse))?;
                }
            }
            if cmd == CMD_SELECT && sift_json_build_object_calls(parse.cast()) {
                if let Some(cur_q) = PgRef::<pg_sys::Query>::from_raw(parse.cast()) {
                    planner::json_build_object_swap(cur_q)?;
                }
            }
            if agg_query_reads_rls(parse) {
                best = cte_plan_query_op(pctx, parse)?;
                return Ok(());
            }
            if cmd == CMD_SELECT && (has_cte || has_sub_links || has_gsets) {
                if planner::pg_try(|| crate::plan::cte::exports::sift_agg_prune_grouping_sets(parse))? {
                    planner::pg_try(|| crate::plan::cte::exports::sift_agg_plain_grouping_sets(parse))?;
                }
            }
            crate::plan::host::snapshot::bump_ast_memo_gen();
            if has_cte {
                probe_once = sift_cte_probe_once_begin();
            }
            if cmd == CMD_SELECT {
                let mut out = 0;
                planner::call_host(|e| {
                    planner::sift_pg_plan_cte_plan_union_buckets_alternative(
                        pctx,
                        parse.cast(),
                        caller.cast(),
                        &raw mut out,
                        e,
                    )
                })?;
                best = crate::pg::node_ptr(out);
                if !best.is_null() {
                    return Ok(());
                }
            }
            let (mut dimensions, mut dcx) = cte_prepare_variant(
                parse,
                caller.cast(),
                c"sift inlined dimensions plan",
                has_cte,
                agg_scope,
                &mut dw,
            )?;
            let collapsed = dw.union_collapsed
                && dw.scope_keys == 0
                && dw.union_raising_rels.is_null()
                && !dw.full_join_order_needed
                && !agg_force;
            let mut kept_done = false;
            let mut alt: *mut sift_abi::PgNode = ptr::null_mut();
            let mut cx: *mut sift_abi::PgNode = ptr::null_mut();
            let mut best_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
            let mut lcx: *mut sift_abi::PgNode = ptr::null_mut();
            let mut lat: *mut sift_abi::PgNode = ptr::null_mut();
            if collapsed && dw.plain_dimension {
                best = plan_kept_dimensions(
                    pctx,
                    parse,
                    dimensions,
                    &mut dw,
                    dcx,
                    caller.cast(),
                    &mut plain,
                    &mut plain_cx,
                    &mut kept_done,
                )?;
                if !best.is_null() {
                    return Ok(());
                }
                dimensions = ptr::null_mut();
                dcx = ptr::null_mut();
            } else if collapsed {
                best = cte_plan_dim_alt(
                    pctx,
                    dimensions,
                    parse,
                    &mut dw,
                    agg_scope,
                    dcx,
                    ptr::null_mut(),
                    &mut plain,
                    &mut plain_cx,
                )?;
                if !best.is_null() {
                    return Ok(());
                }
                if !dw.scope_dimensions {
                    kept_done = true;
                }
                dimensions = ptr::null_mut();
                dcx = ptr::null_mut();
            } else if !dw.scope_dimensions || !agg_scope {
                w = dw;
                alt = dimensions;
                cx = dcx;
                dimensions = ptr::null_mut();
                dcx = ptr::null_mut();
                if !w.full_join_order_needed {
                    postgres = ptr::null_mut();
                }
            }
            if has_cte && cmd == CMD_SELECT && !agg_force && dw.lateral_share_eligible {
                lcx = planner::mem_allocset_create(
                    sift_pg_base::pg::McxtRef::from_raw(caller),
                    c"sift shared lateral cte plan",
                )?
                .cast();
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(lcx.cast());
                planner::call_host(|e| planner::sift_pg_plan_sift_plan_count(e))?;
                if let Some(cur_n) = PgRef::<pg_sys::Node>::from_raw(parse.cast()) {
                    lat = planner::copy_object(cur_n)?;
                }
            }
            if !dimensions.is_null() {
                if !dw.full_join_order_needed {
                    postgres = ptr::null_mut();
                }
                let mut plain_u = u64::from(postgres.is_null());
                planner::call_host(|e| {
                    planner::sift_pg_plan_cte_plan_plain_in(
                        pctx,
                        parse.cast(),
                        caller.cast(),
                        (&raw mut plain_cx).cast(),
                        (&raw mut dw).cast(),
                        postgres,
                        &raw mut plain_u,
                        1,
                        e,
                    )
                })?;
                plain = crate::pg::node_ptr(plain_u);
                best = cte_plan_dim_alt(
                    pctx,
                    dimensions,
                    parse,
                    &mut dw,
                    agg_scope,
                    dcx,
                    plain,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
                if best != plain {
                    best_cx = dcx.cast();
                } else {
                    dimensions = ptr::null_mut();
                }
            }
            if dimensions.is_null() {
                if alt.is_null() {
                    if !plain.is_null()
                        && (kept_done
                            || !sift_agg_union_scans_safe(
                                plain.cast_const().cast(),
                                dw.union_raising_rels.cast_const().cast(),
                                true,
                            ))
                    {
                        best = plain;
                    } else {
                        let (a_q, a_cx) =
                            cte_prepare_variant(parse, caller.cast(), c"sift rewritten plan", has_cte, false, &mut w)?;
                        alt = a_q;
                        cx = a_cx;
                        if w.full_join_order_needed || dw.full_join_order_needed {
                            w.full_join_order_needed = true;
                            dw.full_join_order_needed = true;
                        } else {
                            postgres = ptr::null_mut();
                        }
                    }
                }
                if !alt.is_null() {
                    let mut best_u = u64_p(postgres);
                    planner::call_host(|e| {
                        planner::sift_pg_plan_cte_plan_cte_alternative(
                            pctx,
                            parse.cast(),
                            alt,
                            (&raw mut w).cast(),
                            caller.cast(),
                            cx,
                            (&raw mut plain).cast(),
                            (&raw mut plain_cx).cast(),
                            (&raw mut best_cx).cast(),
                            &raw mut best_u,
                            e,
                        )
                    })?;
                    best = crate::pg::node_ptr(best_u);
                }
            }
            if !lat.is_null() {
                if sift_cte_plan_has_repeated_lateral_work(best, (&raw const memo) as *mut sift_abi::PgNode) {
                    let mut best_u = u64_p(plain);
                    planner::call_host(|e| {
                        planner::sift_pg_plan_cte_plan_lateral_share_alternative(
                            pctx,
                            parse.cast(),
                            lat,
                            lcx,
                            (&raw mut memo).cast(),
                            dw.join_origins.cast_mut(),
                            caller.cast(),
                            best,
                            best_cx.cast(),
                            &raw mut best_u,
                            e,
                        )
                    })?;
                    best = crate::pg::node_ptr(best_u);
                } else {
                    pg_mcxt_delete(lcx.cast());
                }
            }
            Ok(())
        })();
        if probe_once {
            sift_cte_probe_once_end(false);
        }
        if !plain_cx.is_null() && best != plain {
            pg_mcxt_delete(plain_cx);
        }
        if let Some(ht) = PgRef::<pg_sys::HTAB>::from_raw(memo.rels.cast()) {
            planner::hash_destroy(ht);
        }
        run_res?;
        if !dw.join_origins.is_null() {
            planner::pg_try(|| {
                crate::plan::cte::exports::sift_cte_restore_join_origins(best, dw.join_origins.cast_mut())
            })?;
        }
        Ok(best)
    }
}
pub unsafe extern "C" fn sift_rs_plan_statement(
    parse: *mut sift_abi::PgNode,
    pctx: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        out = plan_statement_impl(parse, pctx)?;
        Ok(())
    });
    out
}
pub use crate::plan::ir::emit_cost::*;

sift_pg_base::from_zeros!(CCteWalk);
