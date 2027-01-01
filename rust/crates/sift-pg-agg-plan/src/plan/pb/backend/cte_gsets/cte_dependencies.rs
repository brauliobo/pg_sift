use super::*;
use crate::plan::cte::scan;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, read};
use crate::plan::host::pg;
use core::ffi::CStr;
use core::ptr;
use sift_abi::{HostMemCtx, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type CxOpt<'a> = Option<PgRef<'a, HostMemCtx>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

pub(crate) struct WalkFlags {
    pub(crate) fences: i64,
    pub(crate) skipped: i64,
    pub(crate) hits: i64,
    pub(crate) flags: u64,
}
pub(crate) fn walk_flags(walk: NodeOpt<'_>) -> WalkFlags {
    let walk = ptr_of(walk);
    let uc = fd_get(walk, FD_CTEWALK_UNION_COLLAPSED);
    let sa = fd_get(walk, FD_CTEWALK_SERIAL_APPEND_NEEDED);
    let fj = fd_get(walk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED);
    let ueb = fd_get(walk, FD_CTEWALK_UNION_EXACT_BOUNDED);
    let urr = fd_ptr(walk, FD_CTEWALK_UNION_RAISING_RELS);
    let ma = fd_get(walk, FD_CTEWALK_MATERIALIZED_AGG);
    let sd = fd_get(walk, FD_CTEWALK_SCOPE_DIMENSIONS);
    let pd = fd_get(walk, FD_CTEWALK_PLAIN_DIMENSION);
    let ml = fd_get(walk, FD_CTEWALK_MATERIALIZED_LATERAL);
    WalkFlags {
        flags: uc
            | (sa << 1)
            | (fj << 2)
            | (u64::from(ueb != 0 && urr.is_null()) << 3)
            | (ma << 4)
            | (u64::from(urr.is_null()) << 5)
            | (sd << 6)
            | (pd << 7)
            | (ml << 8),
        fences: fd_get(walk, FD_CTEWALK_FOUND) as i64,
        skipped: fd_get(walk, FD_CTEWALK_SCOPE_KEYS) as i64,
        hits: fd_get(walk, FD_CTEWALK_HOISTED) as i64,
    }
}
pub(crate) fn deferred_hit<'a>(query: NodeOpt<'a>, count: i32) -> Result<(NodeOpt<'a>, i32), sift_host::SiftError> {
    let h = sift_cte_hit_deferred_fences(query, count)?;
    let n = if h.is_null() { 0 } else { crate::plan::host::client::bitmap(h.cast()).count() as i32 };
    // SAFETY: `h` is null or a live bitmapset returned by `sift_cte_hit_deferred_fences`.
    Ok((unsafe { PgRef::from_raw(h) }, n))
}
pub(crate) fn deferred_wrap<'a>(
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
    predicates: NodeOpt<'a>,
    partial: bool,
) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let mut pq = ptr_of(predicates);
    sift_cte_wrap_deferred_fences(query, walk)?;
    if partial {
        sift_cte_tag_deferred_fences(query, walk);
        pq = pg::ast_copy(pq)?;
        sift_cte_restore_deferred_fences(query);
    }
    let _ = pg::bms_free(ptr_of(walk))?;
    // SAFETY: `pq` is null or a live copied `Query`.
    Ok(unsafe { PgRef::from_raw(pq) })
}
pub(crate) fn deferred_fences<'a>(
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
) -> Result<(NodeOpt<'a>, NodeOpt<'a>), sift_host::SiftError> {
    let walk_p = ptr_of(walk);
    let df = fd_ptr(walk_p, FD_CTEWALK_DEFERRED_FENCE_RTES);
    // SAFETY: `df` is null or a live PG node list from `walk`.
    let fn_ = sift_cte_collect_deferred_fences(query, unsafe { PgRef::from_raw(df) })?;
    let _ = pg::free_list(df)?;
    fd_set_ptr(walk_p, FD_CTEWALK_DEFERRED_FENCE_RTES, ptr::null_mut::<PgNode>());
    // SAFETY: `fn_` is null or a live fence list returned by `sift_cte_collect_deferred_fences`.
    let fn_r = unsafe { PgRef::from_raw(fn_) };
    let q = if fn_r.is_some() {
        sift_cte_tag_deferred_fences(fn_r, None);
        let cp = pg::ast_copy(ptr_of(query))?;
        sift_cte_restore_deferred_fences(fn_r);
        // SAFETY: `cp` is a live copied `Query`.
        unsafe { PgRef::from_raw(cp) }
    } else {
        query
    };
    Ok((q, fn_r))
}
pub(crate) fn join_order(
    plain: NodeOpt<'_>,
    trial: NodeOpt<'_>,
    walk: NodeOpt<'_>,
    swapped: bool,
) -> Result<bool, sift_host::SiftError> {
    use crate::plan::cte::{join_order::JoinPlans, leaf::JoinOriginsRs};
    let origins = fd_ptr(ptr_of(walk), FD_CTEWALK_JOIN_ORIGINS).cast::<JoinOriginsRs>();
    let Some(origins) = (unsafe { origins.as_ref() }) else { return Ok(false) };
    sift_plan_ir::cte::join_order_driver::run_join_orders_match(&mut JoinPlans(origins), plain, trial, swapped)
}
pub(crate) fn union_safe(query: NodeOpt<'_>, walk: NodeOpt<'_>, plain: bool) -> bool {
    let (qr, rels) = unsafe {
        (
            PgRef::from_raw(ptr_of(query).cast()),
            sift_pg_base::pg::borrow::PgOidList::from_raw(fd_ptr(ptr_of(walk), FD_CTEWALK_UNION_RAISING_RELS).cast()),
        )
    };
    crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe(qr, rels, plain)
}
pub(crate) fn tag_inputs(query: NodeOpt<'_>, walk: NodeOpt<'_>) -> Result<(), sift_host::SiftError> {
    let origins = fd_ptr(ptr_of(walk), FD_CTEWALK_JOIN_ORIGINS);
    // SAFETY: `origins` is null or a live PG node.
    sift_cte_tag_join_inputs(query, unsafe { PgRef::from_raw(origins) })
}
pub(crate) fn reader_context<'a>(parent: CxOpt<'a>, name: &CStr) -> Result<CxOpt<'a>, sift_host::SiftError> {
    let cx = pg::create_context(ptr_of(parent).cast(), name.as_ptr().cast_mut().cast())?.cast();
    // SAFETY: `cx` is a newly created live PostgreSQL memory context.
    Ok(unsafe { PgRef::from_raw(cx) })
}
pub(crate) fn prepare_filters(query: NodeOpt<'_>, walk: NodeOpt<'_>) -> Result<(), sift_host::SiftError> {
    let walk = ptr_of(walk);
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    fd_set_ptr(walk, FD_CTEWALK_KEEP_MATERIALIZED, km);
    let (collapsed, raising_rels, exact) = crate::plan::rewrites::union_collapse::union_cte_collapse(ptr_of(query))?;
    fd_set_ptr(walk, FD_CTEWALK_UNION_RAISING_RELS, raising_rels);
    fd_set(walk, FD_CTEWALK_UNION_EXACT_BOUNDED, u64::from(exact));
    fd_set(walk, FD_CTEWALK_UNION_COLLAPSED, u64::from(collapsed));
    Ok(())
}
pub(crate) fn values_rows<'a>(
    root: NodeOpt<'a>,
    relation: NodeOpt<'a>,
    values: PgListRef<'a, sys::Node>,
) -> NodeOpt<'a> {
    let p = crate::plan::cte::exports::sift_cte_resolve_rte_values_rows(root, relation, values, 0).ok().flatten()?;
    // SAFETY: `p` is a live values list returned by `sift_cte_resolve_rte_values_rows`.
    unsafe { PgRef::from_raw(p.cast()) }
}
pub(crate) fn values_relation(
    copy: NodeOpt<'_>,
    rt: NodeOpt<'_>,
    vl: NodeOpt<'_>,
    index: i64,
) -> Result<(), sift_host::SiftError> {
    let (copy, rt, vl) = (ptr_of(copy), ptr_of(rt), ptr_of(vl));
    let vr = pg::make_or_copy(2, ptr::null_mut())?;
    fd_set(vr, FD_RANGETBLENTRY_RTEKIND, 5);
    fd_set_ptr(vr, FD_RANGETBLENTRY_VALUES_LISTS, vl);
    for fd in [
        FD_RANGETBLENTRY_COLTYPES,
        FD_RANGETBLENTRY_COLTYPMODS,
        FD_RANGETBLENTRY_COLCOLLATIONS,
        FD_RANGETBLENTRY_ALIAS,
        FD_RANGETBLENTRY_EREF,
    ] {
        fd_set_ptr(vr, fd, pg::ast_copy(fd_ptr(rt, fd))?);
    }
    fd_set(vr, FD_RANGETBLENTRY_INFROMCL, fd_get(rt, FD_RANGETBLENTRY_INFROMCL));
    crate::plan::host::client::list_replace(read::query_rtable(copy).cast(), index, vr);
    Ok(())
}
pub(crate) fn copy_values<'a>(
    pp: crate::plan::pb::cte::PlannerParams<'a>,
    alt_snap: NodeOpt<'a>,
    plan_cx: CxOpt<'a>,
    caller_cx: CxOpt<'a>,
    plain: NodeOpt<'a>,
    rewritten: Option<PgRef<'a, sys::PlannedStmt>>,
) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default();
    ap.set_p_slice(
        0,
        &[
            ptr_of(pp.parse),
            pp.query_string.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()),
            ptr_of(pp.bound_params),
            ptr_of(alt_snap),
            ptr_of(plan_cx).cast(),
            ptr_of(caller_cx).cast(),
            ptr_of(plain),
            ptr_of(rewritten).cast(),
        ],
    );
    ap.kind = pp.cursor_options as i64;
    let out = op_d(3, 3, ap)?.query.cast();
    // SAFETY: `out` is null or a live `PlannedStmt` returned by the planner hook.
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(crate) fn local_walk<'a>(
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
    filters: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let lw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    fd_set_ptr(lw, FD_CTEWALK_MEMO, ptr_of(walk));
    fd_set_ptr(lw, FD_CTEWALK_JOIN_ORIGINS, ptr_of(filters));
    fd_set(lw, FD_CTEWALK_SHARE_LATERAL, 1);
    fd_set_ptr(lw, FD_CTEWALK_KEEP_MATERIALIZED, km);
    // SAFETY: `lw` is a newly allocated `CteWalk`.
    Ok(unsafe { PgRef::from_raw(lw) })
}
pub(crate) fn store_cost(query: NodeOpt<'_>, walk: NodeOpt<'_>) -> Result<f64, sift_host::SiftError> {
    // SAFETY: `FD_CTEWALK_SHARED_LATERAL_NAMES` is a live string list on `walk`.
    let names = unsafe { PgListRef::from_raw(fd_ptr(ptr_of(walk), FD_CTEWALK_SHARED_LATERAL_NAMES).cast()) };
    sift_cte_tuplestore_cost(query, names)
}
pub(crate) fn union_budget(query: NodeOpt<'_>) -> Result<(bool, i32), sift_host::SiftError> {
    let mut ma: c_int = 0;
    let allowed = crate::plan::host::invoke::bool_ptr_ptr(
        sift_agg_union_buckets_rewrite as *mut PgNode,
        ptr_of(query),
        (&raw mut ma).cast(),
    )? != 0;
    Ok((allowed, ma))
}
pub(crate) fn prepare_proof(
    ow: NodeOpt<'_>,
    cte: NodeOpt<'_>,
    wk: NodeOpt<'_>,
    mark_dimensions: bool,
) -> Result<bool, sift_host::SiftError> {
    let (ow_p, cte_p, wk_p) = (ptr_of(ow), ptr_of(cte), ptr_of(wk));
    let ap = crate::plan::host::operations::ApPlanHooks {
        query: ow_p.cast(),
        sql: cte_p.cast(),
        statement: wk_p.cast(),
        ..Default::default()
    };
    if op_d(3, 4, ap)?.action == 0
        || crate::plan::host::client::contains_ptr(field_pointer(wk_p, FD_CTEWALK_KEEP_MATERIALIZED).cast(), cte_p) != 0
    {
        return Ok(false);
    }
    let _oc = scan::enter_proof_cx_rs(wk_p)?;
    let top = fd_ptr(wk_p, FD_CTEWALK_TOP);
    let sq = fd_ptr(wk_p, FD_CTEWALK_SAFE_QUERIES);
    let fc = fd_ptr(wk_p, FD_CTEWALK_FOLDED_CACHE);
    let kd = u64::from(sift_plan_ir::cte::scope_driver::run_cte_quiet_dimension(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(cte_p.cast()),
        crate::plan::bridge::pg_ast::from_ptr(top.cast()),
        crate::plan::bridge::pg_ast::from_ptr(ow_p.cast()),
        crate::plan::bridge::pg_ast::from_ptr(sq.cast()),
        crate::plan::bridge::pg_ast::from_ptr(fc.cast()),
    )?);
    drop(_oc);
    if kd == 0 {
        return Ok(false);
    }
    fd_set(wk_p, FD_CTEWALK_SCOPE_DIMENSIONS, 1);
    if mark_dimensions {
        if kd == 1 {
            fd_set(wk_p, FD_CTEWALK_PLAIN_DIMENSION, 1);
        }
        fd_set(cte_p, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
        fd_set(wk_p, FD_CTEWALK_FOUND, (fd_get(wk_p, FD_CTEWALK_FOUND) as i64 + 1) as u64);
    }
    Ok(true)
}
pub(crate) fn end_proof(owner: NodeOpt<'_>, w: NodeOpt<'_>, scope_only: bool) -> Result<(), sift_host::SiftError> {
    let w = ptr_of(w);
    let pcx = fd_ptr(w, FD_CTEWALK_PROOF_CX);
    let mm = fd_ptr(w, FD_CTEWALK_MEMO);
    let km = fd_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED);
    let hr = fd_ptr(w, FD_CTEWALK_HOIST_READS);
    let fr = fd_ptr(w, FD_CTEWALK_FENCE_RTES);
    if !pcx.is_null() {
        let _ = pg::delete_context(pcx)?;
    }
    fd_set_ptr(w, FD_CTEWALK_PROOF_CX, ptr::null_mut::<PgNode>());
    fd_set_ptr(w, FD_CTEWALK_FOLDED_CACHE, ptr::null_mut::<PgNode>());
    fd_set_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED, ptr::null_mut::<PgNode>());
    let wq = fd_ptr(mm, FD_SCANMEMO_WITH_QUERIES);
    let _ = pg::free_list(wq)?;
    fd_set_ptr(mm, FD_SCANMEMO_WITH_QUERIES, ptr::null_mut::<PgNode>());
    let _ = pg::free_list(km)?;
    if !scope_only {
        let mut h: c_int = fd_get(w, FD_CTEWALK_HOISTED) as i32;
        // SAFETY: `hr` and `fr` are null or live planner node lists.
        unsafe {
            for rd in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(hr.cast()) {
                let ow = PgRef::from_raw(fd_ptr(rd, FD_CTEREAD_KEY_OWNER));
                let cte = PgRef::from_raw(fd_ptr(rd, FD_CTEREAD_KEY_CTE));
                let deps = PgRef::from_raw(fd_ptr(rd, FD_CTEREAD_DEPS));
                sift_cte_hoist_in_body_and_deps(owner, ow, cte, deps, &mut h)?;
            }
            fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
            let _ = pg::free_list(hr)?;
            fd_set_ptr(w, FD_CTEWALK_HOIST_READS, ptr::null_mut::<PgNode>());
            for item in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(fr.cast()) {
                sift_cte_wrap_rte_offset_zero(PgRef::from_raw(item))?;
            }
        }
        let _ = pg::free_list(fr)?;
        fd_set_ptr(w, FD_CTEWALK_FENCE_RTES, ptr::null_mut::<PgNode>());
    }
    let ap = crate::plan::host::operations::ApPlanHooks { query: w.cast(), ..Default::default() };
    let _ = op_d(3, 5, ap)?;
    Ok(())
}
pub(crate) fn new_walk<'a>(walk: NodeOpt<'a>) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let aw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
    fd_set_ptr(aw, FD_CTEWALK_MEMO, fd_ptr(ptr_of(walk), FD_CTEWALK_MEMO));
    // SAFETY: `aw` is a newly allocated `CteWalk`.
    Ok(unsafe { PgRef::from_raw(aw) })
}
pub fn plan_readers<'a>(
    params: crate::plan::pb::cte::PlannerParams<'a>,
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    let (query_p, walk_p) = (ptr_of(query), ptr_of(walk));
    if fd_get(walk_p, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
        sift_plan_ir::cte::join_pin_driver::run_tag_join_inputs(
            &mut crate::plan::bridge::pg_ast::PgCteHost,
            crate::plan::bridge::pg_ast::from_ptr(query_p.cast()),
            crate::plan::bridge::pg_ast::from_ptr(fd_ptr(walk_p, FD_CTEWALK_JOIN_ORIGINS).cast()),
        )?;
    }
    sift_plan_ir::cte::scan_driver::run_move_readers(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(query_p.cast()),
    )?;
    params.hybrid_plan(query)
}
