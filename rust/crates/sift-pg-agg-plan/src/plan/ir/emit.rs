use crate::hooks::pg_mcxt_delete;
use crate::hooks::sift_json_build_object_calls;
use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::ile::safety::agg_query_reads_rls;
use crate::plan::bridge::ast_helpers::sift_agg_query_has_or;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::{
    aggref_fields, cur_mcxt, list_len, list_nth, node_kind, query_fields, range_table_fields,
    target_entry_fields,
};
pub use crate::plan::consts::{CMD_SELECT, CMD_UTILITY, RTE_RELATION_WORD as RTE_RELATION};
use crate::plan::cte::exports::{
    sift_cte_plan_has_repeated_lateral_work, sift_cte_probe_once_begin, sift_cte_probe_once_end,
};
use crate::plan::join::pg::u64_p;
use crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe;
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
    pub ctes: *mut sift_abi::PgNode,
    pub rels: *mut sift_abi::PgNode,
    pub names: *mut sift_abi::PgNode,
    pub with_queries: *mut sift_abi::PgNode,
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
    let mut a = planner::CtePlanQuery::default();
    a.arg0 = pctx;
    a.arg1 = q.cast();
    a.execute()?;
    Ok(a.value0 as usize as *mut sift_abi::PgNode)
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
    let q = crate::plan::pb::cte::cte_prepare_variant_rs(
        parse,
        caller.cast(),
        name.as_ptr().cast_mut().cast(),
        has_cte,
        mark_dims,
        w.cast(),
        &raw mut cx,
    )?;
    Ok((q, cx.cast()))
}
#[derive(Debug)]
pub struct CtePlanDimAltArgs {
    pub pctx: *mut sift_abi::PgNode,
    pub q: *mut sift_abi::PgNode,
    pub orig: *mut sift_abi::PgNode,
    pub w: *mut CCteWalk,
    pub mark_dims: bool,
    pub cx: *mut sift_abi::PgNode,
    pub plain: *mut sift_abi::PgNode,
    pub plain_out: *mut *mut sift_abi::PgNode,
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
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut a = planner::CtePlanDimensionAlternative {
        arg0: pctx,
        arg1: q.cast(),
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
    Ok(a.value0 as usize as *mut sift_abi::PgNode)
}
pub fn mcxt_switch(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    let mut a = planner::MemoryContextSwitchTo::default();
    a.arg0 = cx.cast();
    a.execute()
}
#[derive(Debug)]
pub struct PlanKeptDimensionsArgs<'a0> {
    pub pctx: *mut sift_abi::PgNode,
    pub parse: *mut sift_abi::PgNode,
    pub dimensions: *mut sift_abi::PgNode,
    pub dw: *mut CCteWalk,
    pub dcx: *mut sift_abi::PgNode,
    pub caller: *mut sift_abi::PgNode,
    pub plain_out: *mut *mut sift_abi::PgNode,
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
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
        let k = node_kind(ti[0].cast_const().cast());
        if !matches!(k, 1 | 2 | 9) {
            return true;
        }
    }
    false
}
pub fn plan_statement_impl(
    mut parse: *mut sift_abi::PgNode,
    pctx: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
                            let k = node_kind(expr.cast());
                            if k == 9 {
                                let mut ai = [ptr::null_mut::<PgList>(); 5];
                                let _ = aggref_fields(expr.cast(), ai.as_mut_ptr().cast());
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
                                    if node_kind(ati[0].cast_const().cast()) == 4 {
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
                            if has_func && sift_json_build_object_calls(parse.cast()) {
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
        memo.rels = ma.value0 as usize as *mut sift_abi::PgNode;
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
        let _rls_scope = crate::ile::safety::RlsPlanScope::enter();
        let mut w = CCteWalk::with_memo(&mut memo);
        let mut dw = CCteWalk::with_memo(&mut memo);
        let mut probe_once = false;
        let mut plain_cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        let mut plain: *mut sift_abi::PgNode = ptr::null_mut();
        let mut best: *mut sift_abi::PgNode = ptr::null_mut();
        let run_res = (|| -> Result<(), SiftError> {
            let mut na = planner::AggNormalizeOrMembership::default();
            na.arg0 = parse;
            na.execute()?;
            let has_cte = discovery.has_cte;
            let mut postgres: *mut sift_abi::PgNode = ptr::null_mut();
            if has_cte && cmd == CMD_SELECT {
                let mut joa = planner::CteMarkJoinOrigins::default();
                joa.arg0 = parse;
                joa.execute()?;
                let jo = joa.value0 as usize as *const sift_abi::PgNode;
                w.join_origins = jo;
                dw.join_origins = jo;
                if !jo.is_null() {
                    postgres = parse;
                    let mut ca = planner::CopyObject::default();
                    ca.arg0 = parse;
                    ca.execute()?;
                    parse = ca.value0 as usize as *mut sift_abi::PgNode;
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
            if cmd == CMD_SELECT && sift_json_build_object_calls(parse.cast()) {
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
                ua.arg1 = parse.cast();
                ua.arg3 = caller.cast();
                ua.execute()?;
                best = ua.value0 as usize as *mut sift_abi::PgNode;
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
                lcx = ca.value0 as usize as *mut sift_abi::PgNode;
                mcxt_switch(lcx.cast())?;
                let mut cnt = planner::SiftPlanCount::default();
                cnt.execute()?;
                let mut cpy = planner::CopyObject::default();
                cpy.arg0 = parse;
                cpy.execute()?;
                lat = cpy.value0 as usize as *mut sift_abi::PgNode;
            }
            mcxt_switch(caller)?;
            if !dimensions.is_null() {
                if !dw.full_join_order_needed {
                    postgres = ptr::null_mut();
                }
                let mut pa = planner::CtePlanPlainIn {
                    arg0: pctx,
                    arg1: parse.cast(),
                    arg2: caller.cast(),
                    arg3: (&raw mut plain_cx).cast(),
                    arg4: (&raw mut dw).cast(),
                    arg6: postgres,
                    value0: u64::from(postgres.is_null()),
                    value1: 1,
                    ..Default::default()
                };
                pa.execute()?;
                plain = pa.value0 as usize as *mut sift_abi::PgNode;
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
                        arg1: parse.cast(),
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
                    best = ca.value0 as usize as *mut sift_abi::PgNode;
                }
            }
            if !lat.is_null() {
                if sift_cte_plan_has_repeated_lateral_work(
                    best,
                    (&raw const memo).cast_mut().cast(),
                ) {
                    let mut la = planner::CtePlanLateralShareAlternative {
                        arg0: pctx,
                        arg1: parse.cast(),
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
                    best = la.value0 as usize as *mut sift_abi::PgNode;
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
