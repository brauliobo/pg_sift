use crate::hooks::pg_mcxt_delete;
use crate::hooks::sift_json_build_object_calls;
use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::ile::safety::agg_query_reads_rls;
use crate::plan::abi::ir::{SiftRsCteDriver, SiftRsPathCost};
use crate::plan::bridge::ast_helpers::sift_agg_query_has_or;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::{
    aggref_fields, cur_mcxt, list_len, list_nth, node_kind, plan_fields, planned_statement_fields,
    query_fields, range_table_fields, sift_pg_planner_config, sift_plan_disabled_rs,
    target_entry_fields,
};
pub use crate::plan::consts::{CMD_SELECT, CMD_UTILITY, RTE_RELATION_WORD as RTE_RELATION};
use crate::plan::cte::exports::{
    sift_cte_plan_has_repeated_lateral_work, sift_cte_probe_once_begin, sift_cte_probe_once_end,
};
use crate::plan::cte::trial::{
    SiftRsCteStep, SiftRsPlannedStmtSummary, sift_rs_cte_driver_begin, sift_rs_cte_driver_drop,
    sift_rs_cte_driver_feed, sift_rs_cte_driver_new,
};
use crate::plan::ir::builder::{sift_rs_catalog_drop, sift_rs_query_ir_drop};
use crate::plan::ir::extract::sift_pg_extract_query_ir;
use crate::plan::join::pg::u64_p;
use crate::plan::pb::exports::card::cte_runs_agg_scan;
use crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe;
use crate::plan::scope::route_plan::sift_agg_scope_planned;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
pub const SIFT_HOOK_PLANNER_TOP: u8 = 0;
pub const SIFT_RANK_MIN_ROWS: f64 = 1024.0;
pub const RANK_MAX_KEYS: c_int = 8;
/// Mirror of `ScanMemo` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanMemo {
    pub ctes: *mut c_void,
    pub rels: *mut c_void,
    pub names: *mut c_void,
    pub with_queries: *mut c_void,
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
    pub top: *mut c_void,
    pub memo: *mut CScanMemo,
    pub proof_cx: *mut sift_abi::HostMemCtx,
    pub folded_cache: *mut c_void,
    pub safe_queries: *mut c_void,
    pub hoist_reads: *mut c_void,
    pub keep_materialized: *mut c_void,
    pub fence_rtes: *mut c_void,
    pub deferred_fence_rtes: *mut c_void,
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
    pub shared_lateral_names: *mut c_void,
    pub join_origins: *const c_void,
    pub union_raising_rels: *mut c_void,
}
impl CCteWalk {
    fn with_memo(memo: *mut CScanMemo) -> Self {
        let mut w: Self = FromZeros::new_zeroed();
        w.memo = memo;
        w
    }
}
/* ---- 1. Top-level CTE / Statement Planner ---- */
pub fn cte_plan_query_op(pctx: *mut c_void, q: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = planner::CtePlanQuery::default();
    a.arg0 = pctx;
    a.arg1 = q;
    a.execute()?;
    Ok(a.value0 as usize as *mut c_void)
}
pub fn cte_prepare_variant(
    parse: *mut c_void,
    caller: *mut c_void,
    name: &'static core::ffi::CStr,
    has_cte: bool,
    mark_dims: bool,
    w: *mut CCteWalk,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut a = planner::CtePrepareCteVariant::default();
    a.arg0 = parse;
    a.arg1 = caller;
    a.arg2 = name.as_ptr().cast_mut().cast();
    a.arg3 = w.cast();
    a.value0 = u64::from(has_cte);
    a.value1 = u64::from(mark_dims);
    a.execute()?;
    Ok((a.value0 as usize as *mut c_void, a.arg5))
}
#[derive(Debug)]
pub struct CtePlanDimAltArgs {
    pub pctx: *mut c_void,
    pub q: *mut c_void,
    pub orig: *mut c_void,
    pub w: *mut CCteWalk,
    pub mark_dims: bool,
    pub cx: *mut c_void,
    pub plain: *mut c_void,
    pub plain_out: *mut *mut c_void,
    pub plain_cx: *mut *mut sift_abi::HostMemCtx,
}
pub fn cte_plan_dim_alt(
    CtePlanDimAltArgs {
        pctx,
        q,
        orig,
        w,
        mark_dims,
        cx,
        plain,
        plain_out,
        plain_cx,
    }: CtePlanDimAltArgs,
) -> Result<*mut c_void, SiftError> {
    let mut a = planner::CtePlanDimensionAlternative {
        arg0: pctx,
        arg1: q,
        arg2: orig,
        arg3: w.cast(),
        arg4: cx,
        arg5: plain,
        arg7: plain_out.cast(),
        arg8: plain_cx.cast(),
        value0: u64::from(mark_dims),
        ..Default::default()
    };
    a.execute()?;
    Ok(a.value0 as usize as *mut c_void)
}
pub fn mcxt_switch(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    let mut a = planner::MemoryContextSwitchTo::default();
    a.arg0 = cx.cast();
    a.execute()
}
#[derive(Debug)]
pub struct PlanKeptDimensionsArgs<'a0> {
    pub pctx: *mut c_void,
    pub parse: *mut c_void,
    pub dimensions: *mut c_void,
    pub dw: *mut CCteWalk,
    pub dcx: *mut c_void,
    pub caller: *mut c_void,
    pub plain_out: *mut *mut c_void,
    pub plain_cx: *mut *mut sift_abi::HostMemCtx,
    pub kept_done: &'a0 mut bool,
}
pub fn plan_kept_dimensions(
    PlanKeptDimensionsArgs {
        pctx,
        parse,
        dimensions,
        dw,
        dcx,
        caller,
        plain_out,
        plain_cx,
        kept_done,
    }: PlanKeptDimensionsArgs<'_>,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let (memo, join_origins) = ((*dw).memo, (*dw).join_origins);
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
        mcxt_switch(caller.cast())?;
        let kept = cte_plan_dim_alt(CtePlanDimAltArgs {
            pctx,
            q: kept_q,
            orig: parse,
            w: &mut w,
            mark_dims: false,
            cx,
            plain: ptr::null_mut(),
            plain_out,
            plain_cx,
        })?;
        let mut best = ptr::null_mut();
        if !kept.is_null() {
            let mut qi = [0u64; 8];
            let _ = query_fields(parse, qi.as_mut_ptr().cast());
            let agg_scope = (qi[1] & 65536) != 0;
            best = cte_plan_dim_alt(CtePlanDimAltArgs {
                pctx,
                q: dimensions,
                orig: parse,
                w: dw,
                mark_dims: agg_scope,
                cx: dcx,
                plain: kept,
                plain_out: ptr::null_mut(),
                plain_cx: ptr::null_mut(),
            })?;
            if best != kept {
                pg_mcxt_delete(cx.cast());
            }
        } else {
            *kept_done = !w.full_join_order_needed;
        }
        Ok(best)
    }
}
pub fn notify_cte_driver_begin(parse: *const c_void) -> (*mut SiftRsCteDriver, SiftRsCteStep) {
    unsafe {
        let mut cat = ptr::null_mut();
        let ir = sift_pg_extract_query_ir(
            ptr::null(),
            parse,
            ptr::null(),
            SIFT_HOOK_PLANNER_TOP,
            0,
            &mut cat,
        );
        let cfg = sift_pg_planner_config();
        let drv = sift_rs_cte_driver_new(&cfg);
        let mut step = SiftRsCteStep::default();
        {
            let _ = sift_rs_cte_driver_begin(drv, ir, cat, &mut step);
            sift_rs_query_ir_drop(ir);
            sift_rs_catalog_drop(cat);
        }
        (drv, step)
    }
}
pub fn notify_cte_driver_feed(
    drv: *mut SiftRsCteDriver,
    stmt: *const c_void,
    step: &mut SiftRsCteStep,
) {
    unsafe {
        if drv.is_null() || step.done || stmt.is_null() {
            return;
        }
        let mut si = [ptr::null_mut::<c_void>(); 3];
        let _ = planned_statement_fields(stmt, si.as_mut_ptr().cast());
        let plan_tree = si[0].cast_const();
        if plan_tree.is_null() {
            return;
        }
        let (dis, total) = sift_plan_disabled_rs(plan_tree);
        let mut pi = [0u64; 10];
        let _ = plan_fields(plan_tree, pi.as_mut_ptr().cast());
        let summ = SiftRsPlannedStmtSummary {
            cost: SiftRsPathCost {
                disabled_nodes: dis,
                startup: f64::from_bits(pi[2]),
                total,
            },
            runs_agg_scan: cte_runs_agg_scan(stmt.cast_mut()),
            has_scope: sift_agg_scope_planned(stmt),
            union_scans_safe: true,
            ..SiftRsPlannedStmtSummary::default()
        };
        let _ = sift_rs_cte_driver_feed(drv, &summ, step);
    }
}
pub fn single_plain_rel_rte(rtable: *const PgList) -> Option<(u32, bool)> {
    let n = list_len(rtable.cast());
    let mut only: Option<(u32, bool)> = None;
    for i in 0..n {
        let rte = list_nth(rtable.cast(), i);
        let mut ri = [0u64; 7];
        let _ = range_table_fields(rte, ri.as_mut_ptr().cast());
        if (ri[2] & 32) != 0 {
            continue;
        }
        if only.is_some() || ri[0] != RTE_RELATION || (ri[2] & 1) != 0 {
            return None;
        }
        only = Some((ri[1] as u32, (ri[2] & 2) != 0));
    }
    only
}
pub fn query_has_lateral_rte(rtable: *const PgList) -> bool {
    let n = list_len(rtable.cast());
    for i in 0..n {
        let mut ri = [0u64; 7];
        let _ = range_table_fields(list_nth(rtable.cast(), i), ri.as_mut_ptr().cast());
        if (ri[2] & 1) != 0 {
            return true;
        }
    }
    false
}
pub fn tlist_has_func_expr(tlist: *const PgList) -> bool {
    let n = list_len(tlist.cast());
    for i in 0..n {
        let mut ti = [ptr::null_mut::<c_void>(); 5];
        let _ = target_entry_fields(list_nth(tlist.cast(), i), ti.as_mut_ptr().cast());
        let k = node_kind(ti[0]);
        if !matches!(k, 1 | 2 | 9) {
            return true;
        }
    }
    false
}
pub fn plan_statement_impl(
    mut parse: *mut c_void,
    pctx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut qi = [ptr::null_mut::<PgList>(); 8];
        let _ = query_fields(parse, qi.as_mut_ptr().cast());
        let cmd = (qi[0]) as usize as u64;
        let fl = (qi[1]) as usize as u64;
        let enable_agg = (fl & 32768) != 0;
        let agg_scope = (fl & 65536) != 0;
        let agg_force = (fl & 131072) != 0;
        if !enable_agg || (fl & 1) != 0 || (fl & 2) != 0 || cmd == CMD_UTILITY {
            return cte_plan_query_op(pctx, parse);
        }
        let flat_mask = 4 | 8 | 16 | 32 | 64 | 128 | 256 | 512;
        if cmd == CMD_SELECT && (fl & flat_mask) == 0 {
            let rtable = qi[2].cast_const();
            let tlist = qi[3].cast_const();
            if let Some((relid, has_sec)) = single_plain_rel_rte(rtable) {
                if !has_sec {
                    let mut may_factor = false;
                    if (fl & 1024) != 0 {
                        let n = list_len(tlist.cast());
                        'outer: for i in 0..n {
                            let mut ti = [ptr::null_mut::<c_void>(); 5];
                            let _ = target_entry_fields(
                                list_nth(tlist.cast(), i),
                                ti.as_mut_ptr().cast(),
                            );
                            let expr = ti[0].cast_const();
                            let k = node_kind(expr);
                            if k == 9 {
                                let mut ai = [ptr::null_mut::<PgList>(); 5];
                                let _ = aggref_fields(expr, ai.as_mut_ptr().cast());
                                if !ai[0].is_null() {
                                    may_factor = true;
                                    break;
                                }
                                let aargs = ai[1].cast_const();
                                let na = list_len(aargs.cast());
                                for j in 0..na {
                                    let mut ati = [ptr::null_mut::<c_void>(); 5];
                                    let _ = target_entry_fields(
                                        list_nth(aargs.cast(), j),
                                        ati.as_mut_ptr().cast(),
                                    );
                                    if node_kind(ati[0]) == 4 {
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
                        let has_or = sift_agg_query_has_or(parse);
                        let has_func = tlist_has_func_expr(tlist);
                        if (has_or || has_func) && sift_agg_rel_scannable(relid) {
                            if has_or {
                                let mut a = planner::AggNormalizeOrMembership::default();
                                a.arg0 = parse;
                                a.execute()?;
                            }
                            if has_func && sift_json_build_object_calls(parse) {
                                let mut a = planner::JsonBuildObjectSwap::default();
                                a.arg0 = parse;
                                a.execute()?;
                            }
                        }
                        return cte_plan_query_op(pctx, parse);
                    }
                }
            }
        }
        let caller = cur_mcxt();
        let mut memo = CScanMemo::default();
        let mut ma = planner::CteScanMemoTable::default();
        ma.execute()?;
        memo.rels = ma.value0 as usize as *mut c_void;
        let mut discovery = CScanDiscovery {
            memo: &mut memo,
            scannable: false,
            has_cte: false,
            _pad: [0; 6],
        };
        let mut da = planner::CteDiscoverScans::default();
        da.arg0 = parse;
        da.arg1 = (&raw mut discovery).cast();
        let disc_res = da.execute();
        if disc_res.is_err() || !discovery.scannable {
            let mut ha = planner::HashDestroy::default();
            ha.arg0 = memo.rels;
            let _ = ha.execute();
            disc_res?;
            return cte_plan_query_op(pctx, parse);
        }
        let mut rs_driver: *mut SiftRsCteDriver = ptr::null_mut();
        let mut rs_step = SiftRsCteStep::default();
        let mut w = CCteWalk::with_memo(&mut memo);
        let mut dw = CCteWalk::with_memo(&mut memo);
        let mut probe_once = false;
        let mut plain_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut plain: *mut c_void = ptr::null_mut();
        let mut best: *mut c_void = ptr::null_mut();
        let run_res = (|| -> Result<(), SiftError> {
            let mut na = planner::AggNormalizeOrMembership::default();
            na.arg0 = parse;
            na.execute()?;
            let has_cte = discovery.has_cte;
            let mut postgres: *mut c_void = ptr::null_mut();
            if has_cte && cmd == CMD_SELECT {
                let (drv, st) = notify_cte_driver_begin(parse);
                rs_driver = drv;
                rs_step = st;
                let mut joa = planner::CteMarkJoinOrigins::default();
                joa.arg0 = parse;
                joa.execute()?;
                let jo = joa.value0 as usize as *const c_void;
                w.join_origins = jo;
                dw.join_origins = jo;
                if !jo.is_null() {
                    postgres = parse;
                    let mut ca = planner::CopyObject::default();
                    ca.arg0 = parse;
                    ca.execute()?;
                    parse = ca.value0 as usize as *mut c_void;
                }
            }
            if cmd == CMD_SELECT {
                if has_cte || (fl & 8) != 0 || query_has_lateral_rte(qi[2]) {
                    let mut a = planner::AggDropUnusedLaterals::default();
                    a.arg0 = parse;
                    a.execute()?;
                }
                if has_cte || (fl & 8) != 0 || (fl & 32) != 0 {
                    let mut a = planner::AggPlainGroupingSets::default();
                    a.arg0 = parse;
                    a.execute()?;
                }
            }
            if cmd == CMD_SELECT && sift_json_build_object_calls(parse) {
                let mut a = planner::JsonBuildObjectSwap::default();
                a.arg0 = parse;
                a.execute()?;
            }
            if agg_query_reads_rls(parse) {
                best = cte_plan_query_op(pctx, parse)?;
                return Ok(());
            }
            if cmd == CMD_SELECT && (has_cte || (fl & 8) != 0 || (fl & 32) != 0) {
                let mut a = planner::AggPruneGroupingSets::default();
                a.arg0 = parse;
                a.execute()?;
                if a.value0 != 0 {
                    let mut b = planner::AggPlainGroupingSets::default();
                    b.arg0 = parse;
                    b.execute()?;
                }
            }
            if has_cte {
                probe_once = sift_cte_probe_once_begin();
            }
            if cmd == CMD_SELECT {
                let mut ua = planner::CtePlanUnionBucketsAlternative::default();
                ua.arg0 = pctx;
                ua.arg1 = parse;
                ua.arg3 = caller.cast();
                ua.execute()?;
                best = ua.value0 as usize as *mut c_void;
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
            let mut alt: *mut c_void = ptr::null_mut();
            let mut cx: *mut c_void = ptr::null_mut();
            let mut best_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
            let mut lcx: *mut c_void = ptr::null_mut();
            let mut lat: *mut c_void = ptr::null_mut();
            if collapsed && dw.plain_dimension {
                best = plan_kept_dimensions(PlanKeptDimensionsArgs {
                    pctx,
                    parse,
                    dimensions,
                    dw: &mut dw,
                    dcx,
                    caller: caller.cast(),
                    plain_out: &mut plain,
                    plain_cx: &mut plain_cx,
                    kept_done: &mut kept_done,
                })?;
                if !best.is_null() {
                    return Ok(());
                }
            }
            if collapsed {
                mcxt_switch(caller)?;
                best = cte_plan_dim_alt(CtePlanDimAltArgs {
                    pctx,
                    q: dimensions,
                    orig: parse,
                    w: &mut dw,
                    mark_dims: agg_scope,
                    cx: dcx,
                    plain: ptr::null_mut(),
                    plain_out: &mut plain,
                    plain_cx: &mut plain_cx,
                })?;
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
                let mut ca = planner::MemAllocsetCreate::default();
                ca.arg0 = caller.cast();
                ca.arg2 = c"sift shared lateral cte plan".as_ptr().cast_mut().cast();
                ca.execute()?;
                lcx = ca.value0 as usize as *mut c_void;
                mcxt_switch(lcx.cast())?;
                let mut cnt = planner::SiftPlanCount::default();
                cnt.execute()?;
                let mut cpy = planner::CopyObject::default();
                cpy.arg0 = parse;
                cpy.execute()?;
                lat = cpy.value0 as usize as *mut c_void;
            }
            mcxt_switch(caller)?;
            if !dimensions.is_null() {
                if !dw.full_join_order_needed {
                    postgres = ptr::null_mut();
                }
                let mut pa = planner::CtePlanPlainIn {
                    arg0: pctx,
                    arg1: parse,
                    arg2: caller.cast(),
                    arg3: (&raw mut plain_cx).cast(),
                    arg4: (&raw mut dw).cast(),
                    arg6: postgres,
                    value0: u64::from(postgres.is_null()),
                    value1: 1,
                    ..Default::default()
                };
                pa.execute()?;
                plain = pa.value0 as usize as *mut c_void;
                notify_cte_driver_feed(rs_driver, plain, &mut rs_step);
                best = cte_plan_dim_alt(CtePlanDimAltArgs {
                    pctx,
                    q: dimensions,
                    orig: parse,
                    w: &mut dw,
                    mark_dims: agg_scope,
                    cx: dcx,
                    plain,
                    plain_out: ptr::null_mut(),
                    plain_cx: ptr::null_mut(),
                })?;
                notify_cte_driver_feed(rs_driver, best, &mut rs_step);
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
                            || !sift_agg_union_scans_safe(plain, dw.union_raising_rels, true))
                    {
                        best = plain;
                    } else {
                        let (a_q, a_cx) = cte_prepare_variant(
                            parse,
                            caller.cast(),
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
                    mcxt_switch(caller)?;
                    let mut ca = planner::CtePlanCteAlternative {
                        arg0: pctx,
                        arg1: parse,
                        arg2: alt,
                        arg3: (&raw mut w).cast(),
                        arg4: caller.cast(),
                        arg5: cx,
                        arg6: (&raw mut plain).cast(),
                        arg8: (&raw mut plain_cx).cast(),
                        arg9: (&raw mut best_cx).cast(),
                        value0: u64_p(postgres),
                        ..Default::default()
                    };
                    ca.execute()?;
                    best = ca.value0 as usize as *mut c_void;
                    notify_cte_driver_feed(rs_driver, best, &mut rs_step);
                }
            }
            if !lat.is_null() {
                if sift_cte_plan_has_repeated_lateral_work(
                    best,
                    (&raw const memo).cast_mut().cast(),
                ) {
                    let mut la = planner::CtePlanLateralShareAlternative {
                        arg0: pctx,
                        arg1: parse,
                        arg2: lat,
                        arg3: lcx,
                        arg4: (&raw mut memo).cast(),
                        arg5: dw.join_origins.cast_mut(),
                        arg6: caller.cast(),
                        arg7: best,
                        arg9: best_cx.cast(),
                        value0: u64_p(plain),
                        ..Default::default()
                    };
                    la.execute()?;
                    best = la.value0 as usize as *mut c_void;
                } else {
                    pg_mcxt_delete(lcx.cast());
                }
            }
            Ok(())
        })();
        sift_rs_cte_driver_drop(rs_driver);
        if probe_once {
            sift_cte_probe_once_end(false);
        }
        if !plain_cx.is_null() && best != plain {
            pg_mcxt_delete(plain_cx);
        }
        let mut ha = planner::HashDestroy::default();
        ha.arg0 = memo.rels;
        let _ = ha.execute();
        run_res?;
        if !dw.join_origins.is_null() {
            let mut ra = planner::CteRestoreJoinOrigins::default();
            ra.arg0 = best;
            ra.arg1 = dw.join_origins.cast_mut();
            ra.execute()?;
        }
        Ok(best)
    }
}
pub unsafe extern "C" fn sift_rs_plan_statement(
    parse: *mut c_void,
    pctx: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        out = plan_statement_impl(parse, pctx)?;
        Ok(())
    });
    out
}
pub use crate::plan::ir::emit_cost::*;

sift_pg_base::from_zeros!(CCteWalk);
