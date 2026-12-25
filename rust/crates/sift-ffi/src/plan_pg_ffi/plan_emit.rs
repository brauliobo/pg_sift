//! Rust replacement for `plan_emit.c`:
//! Top-level `plan_statement` CTE trial orchestration, partitioned/table/index scan
//! pricing, star-join pass costing, and rank-sort plan rewriting.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg2_planner_ffi::star_abi::{
    CSiftStarShape, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR,
};
use crate::agg2_planner_ffi::star_exec::{sift_star_dense_est, sift_star_table_est};
use crate::agg2_planner_ffi::star_row::sift_star_int_width;
use crate::ffi_guard;
use crate::planner_ir_ffi::cost_scope_ffi::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan,
    sift_rs_star_pass_cost, sift_rs_star_str_bytes,
};
use crate::planner_ir_ffi::cte_ffi::{
    SiftRsCteStep, SiftRsPlannedStmtSummary, sift_rs_cte_driver_begin, sift_rs_cte_driver_drop,
    sift_rs_cte_driver_feed, sift_rs_cte_driver_new, sift_rs_rank_sort_eligible,
};
use crate::planner_ir_ffi::ir_builder::{sift_rs_catalog_drop, sift_rs_query_ir_drop};
use crate::planner_ir_ffi::{SiftRsCatalog, SiftRsCteDriver, SiftRsPathCost};
use crate::r3_aex_ffi::agg_abi::CSiftAggExt;
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_granule_rows;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_rs_call};

use super::agg2_scope::{sift_star_cls_of_type, sift_star_shape_of};
use super::plan_extract::sift_pg_extract_query_ir;
use super::{
    SiftPmLeafArgs, agg_query_reads_rls, cte_runs_agg_scan, cur_mcxt, leaf_op, leaf_q, list_len,
    list_nth, node_kind, sift_agg_part_prune_at_start, sift_agg_query_has_or,
    sift_agg_rel_card_view, sift_agg_rel_scannable, sift_agg_scope_planned, sift_agg_star_budget,
    sift_agg_union_scans_safe, sift_cte_plan_has_repeated_lateral_work, sift_cte_probe_once_begin,
    sift_cte_probe_once_end, sift_json_build_object_calls, sift_pg_planner_config,
    sift_plan_disabled_rs, sift_star_chunks, sift_star_parts_split, sift_store_ops_for_oid,
};

pub(super) const CMD_SELECT: u64 = 1;
pub(super) const CMD_UTILITY: u64 = 6;
pub(super) const RTE_RELATION: u64 = 0;
pub(super) const SIFT_HOOK_PLANNER_TOP: u8 = 0;
pub(super) const SIFT_RANK_MIN_ROWS: f64 = 1024.0;
pub(super) const RANK_MAX_KEYS: c_int = 8;

/// Mirror of `ScanMemo` (`src/agg/plan/cte_scan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CScanMemo {
    pub(super) ctes: *mut c_void,
    pub(super) rels: *mut c_void,
    pub(super) names: *mut c_void,
    pub(super) with_queries: *mut c_void,
}

impl Default for CScanMemo {
    fn default() -> Self {
        Self {
            ctes: ptr::null_mut(),
            rels: ptr::null_mut(),
            names: ptr::null_mut(),
            with_queries: ptr::null_mut(),
        }
    }
}

/// Mirror of `ScanDiscovery` (`src/agg/plan/cte_scan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CScanDiscovery {
    pub(super) memo: *mut CScanMemo,
    pub(super) scannable: bool,
    pub(super) has_cte: bool,
    pub(super) _pad: [u8; 6],
}

/// Mirror of `CteWalk` (`src/agg/plan/cte_scan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CCteWalk {
    pub(super) top: *mut c_void,
    pub(super) memo: *mut CScanMemo,
    pub(super) proof_cx: *mut c_void,
    pub(super) folded_cache: *mut c_void,
    pub(super) safe_queries: *mut c_void,
    pub(super) hoist_reads: *mut c_void,
    pub(super) keep_materialized: *mut c_void,
    pub(super) fence_rtes: *mut c_void,
    pub(super) deferred_fence_rtes: *mut c_void,
    pub(super) scope_dimensions: bool,
    pub(super) plain_dimension: bool,
    pub(super) scope_only: bool,
    pub(super) _pad0: u8,
    pub(super) found: c_int,
    pub(super) scope_keys: c_int,
    pub(super) hoisted: c_int,
    pub(super) serial_append_needed: bool,
    pub(super) full_join_order_needed: bool,
    pub(super) union_collapsed: bool,
    pub(super) union_exact_bounded: bool,
    pub(super) materialized_agg: bool,
    pub(super) share_lateral: bool,
    pub(super) materialized_lateral: bool,
    pub(super) lateral_share_eligible: bool,
    pub(super) shared_lateral_names: *mut c_void,
    pub(super) join_origins: *const c_void,
    pub(super) union_raising_rels: *mut c_void,
}

impl CCteWalk {
    fn with_memo(memo: *mut CScanMemo) -> Self {
        // SAFETY: POD zero-initialization matches C `{.memo = memo}`.
        let mut w: Self = unsafe { core::mem::zeroed() };
        w.memo = memo;
        w
    }
}

/* ---- 1. Top-level CTE / Statement Planner ---- */

pub(super) fn cte_plan_query_op(
    pctx: *mut c_void,
    q: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 0;
    a.p[0] = pctx;
    a.p[1] = q;
    leaf_op(20, &mut a)?;
    Ok(a.u[0] as usize as *mut c_void)
}

pub(super) fn cte_prepare_variant(
    parse: *mut c_void,
    caller: *mut c_void,
    name: &'static core::ffi::CStr,
    has_cte: bool,
    mark_dims: bool,
    w: *mut CCteWalk,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 1;
    a.p[0] = parse;
    a.p[1] = caller;
    a.p[2] = name.as_ptr().cast_mut().cast();
    a.p[3] = w.cast();
    a.u[0] = u64::from(has_cte);
    a.u[1] = u64::from(mark_dims);
    leaf_op(20, &mut a)?;
    Ok((a.u[0] as usize as *mut c_void, a.p[5]))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cte_plan_dim_alt(
    pctx: *mut c_void,
    q: *mut c_void,
    orig: *mut c_void,
    w: *mut CCteWalk,
    mark_dims: bool,
    cx: *mut c_void,
    plain: *mut c_void,
    plain_out: *mut *mut c_void,
    plain_cx: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPmLeafArgs {
        p: [
            pctx,
            q,
            orig,
            w.cast(),
            cx,
            plain,
            ptr::null_mut(),
            plain_out.cast(),
            plain_cx.cast(),
            ptr::null_mut(),
        ],
        u: [u64::from(mark_dims), 0, 0, 0, 0, 0, 0, 0],
        i: [2, 0, 0, 0],
    };
    leaf_op(20, &mut a)?;
    Ok(a.u[0] as usize as *mut c_void)
}

pub(super) fn mcxt_switch(cx: *mut c_void) -> Result<(), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 13;
    a.p[0] = cx;
    leaf_op(1, &mut a)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_kept_dimensions(
    pctx: *mut c_void,
    parse: *mut c_void,
    dimensions: *mut c_void,
    dw: *mut CCteWalk,
    dcx: *mut c_void,
    caller: *mut c_void,
    plain_out: *mut *mut c_void,
    plain_cx: *mut *mut c_void,
    kept_done: &mut bool,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `dw` is valid.
    let (memo, join_origins) = unsafe { ((*dw).memo, (*dw).join_origins) };
    let mut w = CCteWalk::with_memo(memo);
    w.join_origins = join_origins;
    let (kept_q, cx) = cte_prepare_variant(
        parse,
        caller,
        c"sift kept dimensions plan",
        true,
        false,
        &mut w,
    )?;
    mcxt_switch(caller)?;
    let kept = cte_plan_dim_alt(
        pctx,
        kept_q,
        parse,
        &mut w,
        false,
        cx,
        ptr::null_mut(),
        plain_out,
        plain_cx,
    )?;
    let mut best = ptr::null_mut();
    if !kept.is_null() {
        let mut qi = [0u64; 8];
        let _ = leaf_q(4, parse, qi.as_mut_ptr().cast(), 0);
        let agg_scope = (qi[1] & 65536) != 0;
        best = cte_plan_dim_alt(
            pctx,
            dimensions,
            parse,
            dw,
            agg_scope,
            dcx,
            kept,
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        if best != kept {
            // SAFETY: `cx` is a valid PG MemoryContext.
            unsafe { pg_mcxt_delete(cx) };
        }
    } else {
        *kept_done = !w.full_join_order_needed;
    }
    Ok(best)
}

pub(super) fn notify_cte_driver_begin(
    parse: *const c_void,
) -> (*mut SiftRsCteDriver, SiftRsCteStep) {
    let mut cat: *mut SiftRsCatalog = ptr::null_mut();
    // SAFETY: `parse` is valid.
    let ir = unsafe {
        sift_pg_extract_query_ir(
            ptr::null(),
            parse,
            ptr::null(),
            SIFT_HOOK_PLANNER_TOP,
            0,
            &mut cat,
        )
    };
    // SAFETY: `sift_pg_planner_config` is infallible.
    let cfg = unsafe { sift_pg_planner_config() };
    // SAFETY: `&cfg` is valid.
    let drv = unsafe { sift_rs_cte_driver_new(&cfg) };
    let mut step = SiftRsCteStep::default();
    // SAFETY: handles are valid.
    unsafe {
        let _ = sift_rs_cte_driver_begin(drv, ir, cat, &mut step);
        sift_rs_query_ir_drop(ir);
        sift_rs_catalog_drop(cat);
    }
    (drv, step)
}

pub(super) fn notify_cte_driver_feed(
    drv: *mut SiftRsCteDriver,
    stmt: *const c_void,
    step: &mut SiftRsCteStep,
) {
    if drv.is_null() || step.done || stmt.is_null() {
        return;
    }
    let mut si = [0u64; 3];
    let _ = leaf_q(5, stmt, si.as_mut_ptr().cast(), 4);
    let plan_tree = si[0] as usize as *const c_void;
    if plan_tree.is_null() {
        return;
    }
    let (dis, total) = sift_plan_disabled_rs(plan_tree);
    let mut pi = [0u64; 10];
    let _ = leaf_q(5, plan_tree, pi.as_mut_ptr().cast(), 0);
    let summ = SiftRsPlannedStmtSummary {
        cost: SiftRsPathCost {
            disabled_nodes: dis,
            startup: f64::from_bits(pi[2]),
            total,
        },
        // SAFETY: non-throwing queries on `stmt`.
        runs_agg_scan: unsafe { cte_runs_agg_scan(stmt) },
        // SAFETY: non-throwing query on `stmt`.
        has_scope: unsafe { sift_agg_scope_planned(stmt) },
        union_scans_safe: true,
        ..SiftRsPlannedStmtSummary::default()
    };
    // SAFETY: `drv`, `summ`, `step` are valid.
    let _ = unsafe { sift_rs_cte_driver_feed(drv, &summ, step) };
}

pub(super) fn single_plain_rel_rte(rtable: *const c_void) -> Option<(u32, bool)> {
    let n = list_len(rtable);
    let mut only: Option<(u32, bool)> = None;
    for i in 0..n {
        let rte = list_nth(rtable, i);
        let mut ri = [0u64; 7];
        let _ = leaf_q(4, rte, ri.as_mut_ptr().cast(), 1);
        if (ri[2] & 32) != 0 {
            continue;
        }
        if only.is_some() {
            return None;
        }
        if ri[0] != RTE_RELATION || (ri[2] & 1) != 0 {
            return None;
        }
        only = Some((ri[1] as u32, (ri[2] & 2) != 0));
    }
    only
}

pub(super) fn query_has_lateral_rte(rtable: *const c_void) -> bool {
    let n = list_len(rtable);
    for i in 0..n {
        let mut ri = [0u64; 7];
        let _ = leaf_q(4, list_nth(rtable, i), ri.as_mut_ptr().cast(), 1);
        if (ri[2] & 1) != 0 {
            return true;
        }
    }
    false
}

pub(super) fn tlist_has_func_expr(tlist: *const c_void) -> bool {
    let n = list_len(tlist);
    for i in 0..n {
        let mut ti = [0u64; 5];
        let _ = leaf_q(4, list_nth(tlist, i), ti.as_mut_ptr().cast(), 2);
        let k = node_kind(ti[0] as usize as *const c_void);
        if !matches!(k, 1 | 2 | 9) {
            return true;
        }
    }
    false
}

pub(super) fn plan_statement_impl(
    mut parse: *mut c_void,
    pctx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut qi = [0u64; 8];
    let _ = leaf_q(4, parse, qi.as_mut_ptr().cast(), 0);
    let cmd = qi[0];
    let fl = qi[1];
    let enable_agg = (fl & 32768) != 0;
    let agg_scope = (fl & 65536) != 0;
    let agg_force = (fl & 131072) != 0;
    if !enable_agg || (fl & 1) != 0 || (fl & 2) != 0 || cmd == CMD_UTILITY {
        return cte_plan_query_op(pctx, parse);
    }
    let flat_mask = 4 | 8 | 16 | 32 | 64 | 128 | 256 | 512;
    if cmd == CMD_SELECT && (fl & flat_mask) == 0 {
        let rtable = qi[2] as usize as *const c_void;
        let tlist = qi[3] as usize as *const c_void;
        if let Some((relid, has_sec)) = single_plain_rel_rte(rtable) {
            if !has_sec {
                let mut may_factor = false;
                if (fl & 1024) != 0 {
                    let n = list_len(tlist);
                    'outer: for i in 0..n {
                        let mut ti = [0u64; 5];
                        let _ = leaf_q(4, list_nth(tlist, i), ti.as_mut_ptr().cast(), 2);
                        let expr = ti[0] as usize as *const c_void;
                        let k = node_kind(expr);
                        if k == 9 {
                            let mut ai = [0u64; 5];
                            let _ = leaf_q(2, expr, ai.as_mut_ptr().cast(), 7);
                            if ai[0] != 0 {
                                may_factor = true;
                                break;
                            }
                            let aargs = ai[1] as usize as *const c_void;
                            let na = list_len(aargs);
                            for j in 0..na {
                                let mut ati = [0u64; 5];
                                let _ = leaf_q(4, list_nth(aargs, j), ati.as_mut_ptr().cast(), 2);
                                if node_kind(ati[0] as usize as *const c_void) == 4 {
                                    may_factor = true;
                                    break 'outer;
                                }
                            }
                        } else if k != 1 && k != 2 {
                            may_factor = true;
                            break;
                        }
                    }
                }
                if !may_factor {
                    // SAFETY: pure queries on `parse` / `relid`.
                    let has_or = unsafe { sift_agg_query_has_or(parse) };
                    let has_func = tlist_has_func_expr(tlist);
                    if (has_or || has_func) && unsafe { sift_agg_rel_scannable(relid) } {
                        if has_or {
                            let mut a = SiftPmLeafArgs::default();
                            a.i[0] = 11;
                            a.p[0] = parse;
                            leaf_op(20, &mut a)?;
                        }
                        if has_func && unsafe { sift_json_build_object_calls(parse) } {
                            let mut a = SiftPmLeafArgs::default();
                            a.i[0] = 12;
                            a.p[0] = parse;
                            leaf_op(20, &mut a)?;
                        }
                    }
                    return cte_plan_query_op(pctx, parse);
                }
            }
        }
    }

    let caller = cur_mcxt();
    let mut memo = CScanMemo::default();
    let mut ma = SiftPmLeafArgs::default();
    ma.i[0] = 7;
    leaf_op(20, &mut ma)?;
    memo.rels = ma.u[0] as usize as *mut c_void;

    let mut discovery = CScanDiscovery {
        memo: &mut memo,
        scannable: false,
        has_cte: false,
        _pad: [0; 6],
    };
    let mut da = SiftPmLeafArgs::default();
    da.i[0] = 13;
    da.p[0] = parse;
    da.p[1] = (&raw mut discovery).cast();
    let disc_res = leaf_op(20, &mut da);
    if disc_res.is_err() || !discovery.scannable {
        let mut ha = SiftPmLeafArgs::default();
        ha.i[0] = 14;
        ha.p[0] = memo.rels;
        let _ = leaf_op(20, &mut ha);
        disc_res?;
        return cte_plan_query_op(pctx, parse);
    }

    let mut rs_driver: *mut SiftRsCteDriver = ptr::null_mut();
    let mut rs_step = SiftRsCteStep::default();
    let mut w = CCteWalk::with_memo(&mut memo);
    let mut dw = CCteWalk::with_memo(&mut memo);
    let mut probe_once = false;
    let mut plain_cx: *mut c_void = ptr::null_mut();
    let mut plain: *mut c_void = ptr::null_mut();
    let mut best: *mut c_void = ptr::null_mut();

    let run_res = (|| -> Result<(), SiftError> {
        let mut na = SiftPmLeafArgs::default();
        na.i[0] = 11;
        na.p[0] = parse;
        leaf_op(20, &mut na)?;
        let has_cte = discovery.has_cte;
        let mut postgres: *mut c_void = ptr::null_mut();
        if has_cte && cmd == CMD_SELECT {
            let (drv, st) = notify_cte_driver_begin(parse);
            rs_driver = drv;
            rs_step = st;
            let mut joa = SiftPmLeafArgs::default();
            joa.i[0] = 8;
            joa.p[0] = parse;
            leaf_op(20, &mut joa)?;
            let jo = joa.u[0] as usize as *const c_void;
            w.join_origins = jo;
            dw.join_origins = jo;
            if !jo.is_null() {
                postgres = parse;
                let mut ca = SiftPmLeafArgs::default();
                ca.i[0] = 9;
                ca.p[0] = parse;
                leaf_op(20, &mut ca)?;
                parse = ca.u[0] as usize as *mut c_void;
            }
        }
        if cmd == CMD_SELECT {
            if has_cte || (fl & 8) != 0 || query_has_lateral_rte(qi[2] as usize as *const c_void) {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 15;
                a.p[0] = parse;
                leaf_op(20, &mut a)?;
            }
            if has_cte || (fl & 8) != 0 || (fl & 32) != 0 {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 16;
                a.p[0] = parse;
                leaf_op(20, &mut a)?;
            }
        }
        // SAFETY: pure check.
        if cmd == CMD_SELECT && unsafe { sift_json_build_object_calls(parse) } {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 12;
            a.p[0] = parse;
            leaf_op(20, &mut a)?;
        }
        // SAFETY: pure check.
        if unsafe { agg_query_reads_rls(parse) } {
            best = cte_plan_query_op(pctx, parse)?;
            return Ok(());
        }
        if cmd == CMD_SELECT && (has_cte || (fl & 8) != 0 || (fl & 32) != 0) {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 10;
            a.p[0] = parse;
            leaf_op(20, &mut a)?;
            if a.u[0] != 0 {
                let mut b = SiftPmLeafArgs::default();
                b.i[0] = 16;
                b.p[0] = parse;
                leaf_op(20, &mut b)?;
            }
        }
        if has_cte {
            // SAFETY: toggles probe-once flag.
            probe_once = unsafe { sift_cte_probe_once_begin() };
        }
        if cmd == CMD_SELECT {
            let mut ua = SiftPmLeafArgs::default();
            ua.i[0] = 3;
            ua.p[0] = pctx;
            ua.p[1] = parse;
            ua.p[3] = caller;
            leaf_op(20, &mut ua)?;
            best = ua.u[0] as usize as *mut c_void;
            if !best.is_null() {
                return Ok(());
            }
        }
        let (mut dimensions, mut dcx) = cte_prepare_variant(
            parse,
            caller,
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
        let mut alt: *mut c_void = ptr::null_mut();
        let mut cx: *mut c_void = ptr::null_mut();
        let mut best_cx: *mut c_void = ptr::null_mut();
        let mut lcx: *mut c_void = ptr::null_mut();
        let mut lat: *mut c_void = ptr::null_mut();

        if collapsed && dw.plain_dimension {
            best = plan_kept_dimensions(
                pctx,
                parse,
                dimensions,
                &mut dw,
                dcx,
                caller,
                &mut plain,
                &mut plain_cx,
                &mut kept_done,
            )?;
            if !best.is_null() {
                return Ok(());
            }
        }
        if collapsed {
            mcxt_switch(caller)?;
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
        } else if !dw.scope_dimensions {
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
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 12;
            ca.p[0] = caller;
            ca.p[2] = c"sift shared lateral cte plan".as_ptr().cast_mut().cast();
            leaf_op(1, &mut ca)?;
            lcx = ca.u[0] as usize as *mut c_void;
            mcxt_switch(lcx)?;
            let mut cnt = SiftPmLeafArgs::default();
            cnt.i[0] = 18;
            leaf_op(20, &mut cnt)?;
            let mut cpy = SiftPmLeafArgs::default();
            cpy.i[0] = 9;
            cpy.p[0] = parse;
            leaf_op(20, &mut cpy)?;
            lat = cpy.u[0] as usize as *mut c_void;
        }
        mcxt_switch(caller)?;
        if !dimensions.is_null() {
            if !dw.full_join_order_needed {
                postgres = ptr::null_mut();
            }
            let mut pa = SiftPmLeafArgs {
                p: [
                    pctx,
                    parse,
                    caller,
                    (&raw mut plain_cx).cast(),
                    (&raw mut dw).cast(),
                    ptr::null_mut(),
                    postgres,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [u64::from(postgres.is_null()), 1, 0, 0, 0, 0, 0, 0],
                i: [4, 0, 0, 0],
            };
            leaf_op(20, &mut pa)?;
            plain = pa.u[0] as usize as *mut c_void;
            notify_cte_driver_feed(rs_driver, plain, &mut rs_step);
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
            notify_cte_driver_feed(rs_driver, best, &mut rs_step);
            if best != plain {
                best_cx = dcx;
            } else {
                dimensions = ptr::null_mut();
            }
        }
        if dimensions.is_null() {
            if alt.is_null() {
                // SAFETY: `plain` and `dw.union_raising_rels` are valid.
                if !plain.is_null()
                    && (kept_done
                        || !unsafe {
                            sift_agg_union_scans_safe(plain, dw.union_raising_rels, true)
                        })
                {
                    best = plain;
                } else {
                    let (a_q, a_cx) = cte_prepare_variant(
                        parse,
                        caller,
                        c"sift rewritten plan",
                        has_cte,
                        false,
                        &mut w,
                    )?;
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
                mcxt_switch(cx)?;
                let mut ca = SiftPmLeafArgs {
                    p: [
                        pctx,
                        parse,
                        alt,
                        (&raw mut w).cast(),
                        caller,
                        cx,
                        (&raw mut plain).cast(),
                        ptr::null_mut(),
                        (&raw mut plain_cx).cast(),
                        (&raw mut best_cx).cast(),
                    ],
                    u: [postgres as usize as u64, 0, 0, 0, 0, 0, 0, 0],
                    i: [5, 0, 0, 0],
                };
                leaf_op(20, &mut ca)?;
                best = ca.u[0] as usize as *mut c_void;
                notify_cte_driver_feed(rs_driver, best, &mut rs_step);
            }
        }
        if !lat.is_null() {
            // SAFETY: `best` and `memo` are valid.
            if unsafe { sift_cte_plan_has_repeated_lateral_work(best, (&raw const memo).cast()) } {
                let mut la = SiftPmLeafArgs {
                    p: [
                        pctx,
                        parse,
                        lat,
                        lcx,
                        (&raw mut memo).cast(),
                        dw.join_origins.cast_mut(),
                        caller,
                        best,
                        ptr::null_mut(),
                        best_cx,
                    ],
                    u: [plain as usize as u64, 0, 0, 0, 0, 0, 0, 0],
                    i: [6, 0, 0, 0],
                };
                leaf_op(20, &mut la)?;
                best = la.u[0] as usize as *mut c_void;
            } else {
                // SAFETY: `lcx` is a valid PG MemoryContext.
                unsafe { pg_mcxt_delete(lcx) };
            }
        }
        Ok(())
    })();

    // SAFETY: clean up driver, probe_once, plain_cx, memo.rels on all paths.
    unsafe {
        sift_rs_cte_driver_drop(rs_driver);
        if probe_once {
            sift_cte_probe_once_end(false);
        }
    }
    if !plain_cx.is_null() && best != plain {
        // SAFETY: `plain_cx` is valid.
        unsafe { pg_mcxt_delete(plain_cx) };
    }
    let mut ha = SiftPmLeafArgs::default();
    ha.i[0] = 14;
    ha.p[0] = memo.rels;
    let _ = leaf_op(20, &mut ha);
    run_res?;
    if !dw.join_origins.is_null() {
        let mut ra = SiftPmLeafArgs::default();
        ra.i[0] = 17;
        ra.p[0] = best;
        ra.p[1] = dw.join_origins.cast_mut();
        leaf_op(20, &mut ra)?;
    }
    Ok(best)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_statement(
    parse: *mut c_void,
    pctx: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        out = plan_statement_impl(parse, pctx)?;
        Ok(())
    });
    out
}

pub use super::plan_emit_cost::*;
