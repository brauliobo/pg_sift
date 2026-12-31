use crate::hooks::{pg_mcxt_delete, sift_json_build_object_calls};
use crate::ile::keys_src::rel_scannable_impl;
use crate::ile::safety::agg_query_reads_rls;
use crate::plan::bridge::ast_helpers::sift_agg_query_has_or;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{
    aggref_fields, cur_mcxt, node_kind, query_fields, range_table_fields, target_entry_fields,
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
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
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
#[derive(Default)]
struct PlainPlan<'a> {
    stmt: Option<PgRef<'a, sys::PlannedStmt>>,
    context: Option<PgRef<'a, sift_abi::HostMemCtx>>,
}
/* ---- 1. Top-level CTE / Statement Planner ---- */
pub fn cte_plan_query_op(
    pctx: PgRef<'_, sift_abi::PgNode>,
    q: PgRef<'_, sift_abi::PgNode>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = 0;
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_cte_plan_root(pctx.as_ptr(), q.as_ptr().cast(), &raw mut out, e)
    })?;
    Ok(crate::pg::node_ptr(out))
}
pub fn cte_prepare_variant(
    parse: PgRef<'_, sift_abi::PgNode>,
    caller: Option<PgRef<'_, sift_abi::PgNode>>,
    name: &'static core::ffi::CStr,
    has_cte: bool,
    mark_dims: bool,
    w: &mut CCteWalk,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    let (q, _guard) = crate::plan::pb::cte::cte_prepare_variant_guard(
        parse.as_ptr(),
        caller.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
        name.as_ptr().cast(),
        has_cte,
        mark_dims,
        ptr::from_mut(w).cast(),
        &raw mut cx,
    )?;
    Ok((q, cx.cast()))
}
#[allow(clippy::too_many_arguments)]
fn cte_plan_dim_alt(
    pctx: PgRef<'_, sift_abi::PgNode>,
    q: Option<PgRef<'_, sift_abi::PgNode>>,
    orig: PgRef<'_, sift_abi::PgNode>,
    w: &mut CCteWalk,
    mark_dims: bool,
    cx: Option<PgRef<'_, sift_abi::PgNode>>,
    plain: Option<PgRef<'_, sift_abi::PgNode>>,
    saved: Option<&mut PlainPlan<'_>>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut v = u64::from(mark_dims);
    let mut stmt = saved.as_ref().and_then(|p| p.stmt).map_or(ptr::null_mut(), PgRef::as_ptr);
    let mut context = saved.as_ref().and_then(|p| p.context).map_or(ptr::null_mut(), PgRef::as_ptr);
    let (po, pcx) =
        if saved.is_some() { (&raw mut stmt, &raw mut context) } else { (ptr::null_mut(), ptr::null_mut()) };
    let result = planner::call_host(|e| unsafe {
        planner::sift_pg_plan_cte_plan_dimension_alternative(
            pctx.as_ptr(),
            q.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
            orig.as_ptr(),
            ptr::from_mut(w).cast(),
            cx.map_or(ptr::null_mut(), PgRef::as_ptr),
            plain.map_or(ptr::null_mut(), PgRef::as_ptr),
            po.cast(),
            pcx.cast(),
            &raw mut v,
            e,
        )
    });
    if let Some(saved) = saved {
        // The caller owns both outputs, including when a later planning step fails.
        saved.stmt = unsafe { PgRef::from_raw(stmt) };
        saved.context = unsafe { PgRef::from_raw(context) };
    }
    result?;
    Ok(crate::pg::node_ptr(v))
}

#[allow(clippy::too_many_arguments)]
fn plan_kept_dimensions(
    pctx: PgRef<'_, sift_abi::PgNode>,
    parse: PgRef<'_, sift_abi::PgNode>,
    dimensions: Option<PgRef<'_, sift_abi::PgNode>>,
    dw: &mut CCteWalk,
    dcx: Option<PgRef<'_, sift_abi::PgNode>>,
    caller: Option<PgRef<'_, sift_abi::PgNode>>,
    saved: &mut PlainPlan<'_>,
    kept_done: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut qi = [0u64; 8];
    let _ = query_fields(parse.as_ptr(), qi.as_mut_ptr().cast());
    let agg_scope = (qi[1] & 65536) != 0;
    let dim = cte_plan_dim_alt(pctx, dimensions, parse, dw, agg_scope, dcx, None, Some(saved))?;
    if !dim.is_null() {
        return Ok(dim);
    }
    let mut w = CCteWalk { memo: dw.memo, join_origins: dw.join_origins, ..FromZeros::new_zeroed() };
    let (kept_q, cx) = cte_prepare_variant(parse, caller, c"sift kept dimensions plan", true, false, &mut w)?;
    let kept = cte_plan_dim_alt(
        pctx,
        unsafe { PgRef::from_raw(kept_q) },
        parse,
        &mut w,
        false,
        unsafe { PgRef::from_raw(cx) },
        None,
        Some(saved),
    )?;
    if kept.is_null() {
        *kept_done = !w.full_join_order_needed;
    }
    Ok(kept)
}
pub fn single_plain_rel_rte(rtable: PgListRef<'_, sys::Node>) -> Option<(u32, bool)> {
    let mut only: Option<(u32, bool)> = None;
    for rte in rtable.iter().flatten() {
        let mut ri = [0u64; 7];
        let _ = range_table_fields(rte.as_ptr().cast(), ri.as_mut_ptr().cast());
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
pub fn query_has_lateral_rte(rtable: PgListRef<'_, sys::Node>) -> bool {
    rtable.iter().flatten().any(|rte| {
        let mut ri = [0u64; 7];
        let _ = range_table_fields(rte.as_ptr().cast(), ri.as_mut_ptr().cast());
        (ri[2] & 1) != 0
    })
}
pub fn tlist_has_func_expr(tlist: PgListRef<'_, sys::Node>) -> bool {
    tlist.iter().flatten().any(|te| {
        let mut ti = [ptr::null_mut::<c_void>(); 5];
        let _ = target_entry_fields(te.as_ptr().cast(), ti.as_mut_ptr().cast());
        !matches!(node_kind(ti[0].cast_const().cast()), 1 | 2 | 9)
    })
}
pub fn plan_statement_impl(
    mut parse: PgRef<'_, sift_abi::PgNode>,
    pctx: PgRef<'_, sift_abi::PgNode>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let mut qi = [ptr::null_mut::<PgList>(); 8];
        let _ = query_fields(parse.as_ptr(), qi.as_mut_ptr().cast());
        let cmd = (qi[0]) as usize as u64;
        let fl = (qi[1]) as usize as u64;
        let enable_agg = (fl & 32768) != 0;
        let agg_scope = (fl & 65536) != 0;
        let agg_force = (fl & 131072) != 0;
        if !enable_agg || (fl & 1) != 0 || (fl & 2) != 0 || cmd == CMD_UTILITY {
            return cte_plan_query_op(pctx, parse);
        }
        let _rls_scope = crate::ile::safety::RlsPlanScope::enter();
        let flat_mask = 4 | 8 | 16 | 32 | 64 | 128 | 256 | 512;
        if cmd == CMD_SELECT && (fl & flat_mask) == 0 {
            let rtable = PgListRef::from_raw(qi[2].cast());
            let tlist: PgListRef<'_, sys::Node> = PgListRef::from_raw(qi[3].cast());
            if let Some((relid, has_sec)) = single_plain_rel_rte(rtable) {
                if !has_sec {
                    let mut may_factor = false;
                    if (fl & 1024) != 0 {
                        'outer: for te in tlist.iter().flatten() {
                            let mut ti = [ptr::null_mut::<c_void>(); 5];
                            let _ = target_entry_fields(te.as_ptr().cast(), ti.as_mut_ptr().cast());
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
                                for aarg in list_iter_ptr::<sift_abi::PgNode>(aargs.cast()) {
                                    let mut ati = [ptr::null_mut::<c_void>(); 5];
                                    let _ = target_entry_fields(aarg, ati.as_mut_ptr().cast());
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
                        let has_or = sift_agg_query_has_or(parse.as_ptr());
                        let has_func = tlist_has_func_expr(tlist);
                        if (has_or || has_func) && rel_scannable_impl(relid)? {
                            if has_or {
                                planner::pg_try(|| {
                                    crate::plan::tail::key_push::sift_agg_normalize_or_membership(parse.as_ptr().cast())
                                })?;
                            }
                            if has_func && sift_json_build_object_calls(parse.as_ptr().cast()) {
                                planner::json_build_object_swap(parse.as_ptr())?;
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
        let disc_res = planner::call_host(|e| {
            planner::sift_pg_plan_cte_discover_scans(parse.as_ptr(), (&raw mut discovery).cast(), e)
        });
        if disc_res.is_err() || !discovery.scannable {
            planner::hash_destroy(memo.rels);
            disc_res?;
            return cte_plan_query_op(pctx, parse);
        }
        let mut w = CCteWalk { memo: &raw mut memo, ..FromZeros::new_zeroed() };
        let mut dw = w;
        let mut probe_once = false;
        let mut saved = PlainPlan::default();
        let mut best: *mut sift_abi::PgNode = ptr::null_mut();
        let run_res = (|| -> Result<(), SiftError> {
            planner::pg_try(|| crate::plan::tail::key_push::sift_agg_normalize_or_membership(parse.as_ptr().cast()))?;
            let has_cte = discovery.has_cte;
            let mut postgres: *mut sift_abi::PgNode = ptr::null_mut();
            if has_cte && cmd == CMD_SELECT {
                let jo = planner::pg_try(|| crate::plan::cte::exports::sift_cte_mark_join_origins(parse.as_ptr()))?
                    .cast_const();
                w.join_origins = jo;
                dw.join_origins = jo;
                if !jo.is_null() {
                    postgres = parse.as_ptr();
                    if let Some(copied) = PgRef::from_raw(planner::copy_object(parse.as_ptr())?) {
                        parse = copied;
                    }
                }
            }
            if cmd == CMD_SELECT {
                if has_cte || (fl & 8) != 0 || query_has_lateral_rte(PgListRef::from_raw(qi[2].cast())) {
                    planner::pg_try(|| crate::plan::cte::exports::sift_agg_drop_unused_laterals(parse.as_ptr()))?;
                }
                if has_cte || (fl & 8) != 0 || (fl & 32) != 0 {
                    planner::pg_try(|| crate::plan::cte::exports::sift_agg_plain_grouping_sets(parse.as_ptr()))?;
                }
            }
            if cmd == CMD_SELECT && sift_json_build_object_calls(parse.as_ptr().cast()) {
                planner::json_build_object_swap(parse.as_ptr())?;
            }
            if agg_query_reads_rls(parse.as_ptr()) {
                best = cte_plan_query_op(pctx, parse)?;
                return Ok(());
            }
            if cmd == CMD_SELECT && (has_cte || (fl & 8) != 0 || (fl & 32) != 0) {
                if planner::pg_try(|| crate::plan::cte::exports::sift_agg_prune_grouping_sets(parse.as_ptr()))? {
                    planner::pg_try(|| crate::plan::cte::exports::sift_agg_plain_grouping_sets(parse.as_ptr()))?;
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
                        pctx.as_ptr(),
                        parse.as_ptr().cast(),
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
                PgRef::from_raw(caller.cast()),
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
                    PgRef::from_raw(dimensions),
                    &mut dw,
                    PgRef::from_raw(dcx),
                    PgRef::from_raw(caller.cast()),
                    &mut saved,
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
                    PgRef::from_raw(dimensions),
                    parse,
                    &mut dw,
                    agg_scope,
                    PgRef::from_raw(dcx),
                    None,
                    Some(&mut saved),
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
                lcx = planner::mem_allocset_create(caller.cast(), c"sift shared lateral cte plan".as_ptr())?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(lcx.cast());
                planner::call_host(|e| planner::sift_pg_plan_sift_plan_count(e))?;
                lat = planner::copy_object(parse.as_ptr())?;
            }
            let mut plain = saved.stmt.map_or(ptr::null_mut::<sift_abi::PgNode>(), |p| p.as_ptr().cast());
            let mut plain_cx = saved.context.map_or(ptr::null_mut(), PgRef::as_ptr);
            if !dimensions.is_null() {
                if !dw.full_join_order_needed {
                    postgres = ptr::null_mut();
                }
                let mut plain_u = u64::from(postgres.is_null());
                let result = planner::call_host(|e| {
                    planner::sift_pg_plan_cte_plan_plain_in(
                        pctx.as_ptr(),
                        parse.as_ptr().cast(),
                        caller.cast(),
                        (&raw mut plain_cx).cast(),
                        (&raw mut dw).cast(),
                        postgres,
                        &raw mut plain_u,
                        1,
                        e,
                    )
                });
                saved.context = PgRef::from_raw(plain_cx);

                result?;
                plain = crate::pg::node_ptr(plain_u);
                saved.stmt = PgRef::from_raw(plain.cast());
                best = cte_plan_dim_alt(
                    pctx,
                    PgRef::from_raw(dimensions),
                    parse,
                    &mut dw,
                    agg_scope,
                    PgRef::from_raw(dcx),
                    PgRef::from_raw(plain),
                    None,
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
                                PgRef::from_raw(plain.cast()),
                                PgListRef::from_raw(dw.union_raising_rels.cast()),
                                true,
                            ))
                    {
                        best = plain;
                    } else {
                        let (a_q, a_cx) = cte_prepare_variant(
                            parse,
                            PgRef::from_raw(caller.cast()),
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
                    let mut best_u = u64_p(postgres);
                    let result = planner::call_host(|e| {
                        planner::sift_pg_plan_cte_plan_cte_alternative(
                            pctx.as_ptr(),
                            parse.as_ptr().cast(),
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
                    });
                    saved.context = PgRef::from_raw(plain_cx);
                    saved.stmt = PgRef::from_raw(plain.cast());
                    result?;
                    best = crate::pg::node_ptr(best_u);
                }
            }
            if !lat.is_null() {
                if sift_cte_plan_has_repeated_lateral_work(best, (&raw const memo) as *mut sift_abi::PgNode) {
                    let mut best_u = u64_p(plain);
                    planner::call_host(|e| {
                        planner::sift_pg_plan_cte_plan_lateral_share_alternative(
                            pctx.as_ptr(),
                            parse.as_ptr().cast(),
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
        if let Some(cx) = saved.context
            && best != saved.stmt.map_or(ptr::null_mut(), |p| p.as_ptr().cast())
        {
            pg_mcxt_delete(cx.as_ptr());
        }
        planner::hash_destroy(memo.rels);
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
    let (Some(parse_r), Some(pctx_r)) = (unsafe { PgRef::from_raw(parse) }, unsafe { PgRef::from_raw(pctx) }) else {
        return ptr::null_mut();
    };
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        out = plan_statement_impl(parse_r, pctx_r)?;
        Ok(())
    });
    out
}
pub use crate::plan::ir::emit_cost::*;

sift_pg_base::from_zeros!(CCteWalk);
