use super::*;
use crate::plan::cte::scan;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, read};
use crate::plan::host::pg;
pub(crate) struct WalkFlags {
    pub(crate) fences: i64,
    pub(crate) skipped: i64,
    pub(crate) hits: i64,
    pub(crate) flags: u64,
}
pub(crate) fn walk_flags(walk: *mut sift_abi::PgNode) -> WalkFlags {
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
pub(crate) fn deferred_hit(
    query: *mut sift_abi::PgNode,
    count: i32,
) -> Result<(*mut sift_abi::PgNode, i32), sift_host::SiftError> {
    // SAFETY: `query` is null or a live `PlannedStmt`.
    let h = sift_cte_hit_deferred_fences(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(query) }, count)?;
    let n = if h.is_null() { 0 } else { crate::plan::host::client::bitmap(h.cast()).count() as i32 };
    Ok((h, n))
}
pub(crate) fn deferred_wrap(
    query: *mut sift_abi::PgNode,
    walk: *mut sift_abi::PgNode,
    predicates: *mut sift_abi::PgNode,
    partial: bool,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let mut pq = predicates;
    // SAFETY: `query` and `walk` are null or live PG nodes.
    let (q_r, w_r) =
        unsafe { (sift_pg_base::pg::borrow::PgRef::from_raw(query), sift_pg_base::pg::borrow::PgRef::from_raw(walk)) };
    sift_cte_wrap_deferred_fences(q_r, w_r)?;
    if partial {
        sift_cte_tag_deferred_fences(q_r, w_r);
        pq = pg::ast_copy(predicates)?;
        sift_cte_restore_deferred_fences(q_r);
    }
    let _ = pg::bms_free(walk)?;
    Ok(pq)
}
pub(crate) fn deferred_fences(
    query: *mut sift_abi::PgNode,
    walk: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), sift_host::SiftError> {
    let df = fd_ptr(walk, FD_CTEWALK_DEFERRED_FENCE_RTES);
    // SAFETY: `query` and `df` are null or live PG nodes.
    let fn_ = sift_cte_collect_deferred_fences(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(query) }, unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw(df)
    })?;
    let _ = pg::free_list(df)?;
    fd_set_ptr(walk, FD_CTEWALK_DEFERRED_FENCE_RTES, core::ptr::null_mut::<sift_abi::PgNode>());
    let q = if !fn_.is_null() {
        // SAFETY: `fn_` is a live fence list returned by `sift_cte_collect_deferred_fences`.
        let fn_r = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(fn_) };
        sift_cte_tag_deferred_fences(fn_r, None);
        let cp = pg::ast_copy(query)?;
        sift_cte_restore_deferred_fences(fn_r);
        cp
    } else {
        query
    };
    Ok((q, fn_))
}
pub(crate) fn join_order(
    root: *mut sift_abi::PgNode,
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let origins = fd_ptr(right, FD_CTEWALK_JOIN_ORIGINS);
    // SAFETY: `root`, `left`, and `origins` are null or live PG nodes.
    let (r, l, o) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(root),
            sift_pg_base::pg::borrow::PgRef::from_raw(left),
            sift_pg_base::pg::borrow::PgRef::from_raw(origins),
        )
    };
    sift_cte_same_join_order(r, l, o)
}
pub(crate) fn join_shape(
    root: *mut sift_abi::PgNode,
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let origins = fd_ptr(right, FD_CTEWALK_JOIN_ORIGINS);
    // SAFETY: `root`, `left`, and `origins` are null or live PG nodes.
    let (r, l, o) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(root),
            sift_pg_base::pg::borrow::PgRef::from_raw(left),
            sift_pg_base::pg::borrow::PgRef::from_raw(origins),
        )
    };
    sift_cte_swapped_join_order(r, l, o)
}
pub(crate) fn union_safe(query: *mut sift_abi::PgNode, walk: *mut sift_abi::PgNode, plain: bool) -> bool {
    let (qr, rels) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(query.cast()),
            sift_pg_base::pg::borrow::PgOidList::from_raw(fd_ptr(walk, FD_CTEWALK_UNION_RAISING_RELS).cast()),
        )
    };
    crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe(qr, rels, plain)
}
pub(crate) fn tag_inputs(
    query: *mut sift_abi::PgNode,
    walk: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    let origins = fd_ptr(walk, FD_CTEWALK_JOIN_ORIGINS);
    // SAFETY: `query` and `origins` are null or live PG nodes.
    let (q_r, o_r) = unsafe {
        (sift_pg_base::pg::borrow::PgRef::from_raw(query), sift_pg_base::pg::borrow::PgRef::from_raw(origins))
    };
    sift_cte_tag_join_inputs(q_r, o_r)
}
pub(crate) fn reader_context(
    parent: *mut sift_abi::HostMemCtx,
    name: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::HostMemCtx, sift_host::SiftError> {
    Ok(pg::create_context(parent.cast(), name.cast_mut())?.cast())
}
pub(crate) fn prepare_filters(
    query: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    walk: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    fd_set_ptr(walk, FD_CTEWALK_KEEP_MATERIALIZED, km);
    let q_p = query.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    let (collapsed, raising_rels, exact) = crate::plan::rewrites::union_collapse::union_cte_collapse(q_p)?;
    fd_set_ptr(walk, FD_CTEWALK_UNION_RAISING_RELS, raising_rels);
    fd_set(walk, FD_CTEWALK_UNION_EXACT_BOUNDED, u64::from(exact));
    fd_set(walk, FD_CTEWALK_UNION_COLLAPSED, u64::from(collapsed));
    Ok(())
}
pub(crate) fn values_rows(
    root: *mut sift_abi::PgNode,
    relation: *mut sift_abi::PgNode,
    values: *mut sift_abi::PgNode,
) -> Option<*mut sift_abi::PgNode> {
    // SAFETY: `root`, `relation`, and `values` are null or live PG nodes/lists.
    let (r, rel, v) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(root),
            sift_pg_base::pg::borrow::PgRef::from_raw(relation),
            sift_pg_base::pg::borrow::PgListRef::from_raw(values.cast()),
        )
    };
    crate::plan::cte::exports::sift_cte_resolve_rte_values_rows(r, rel, v, 0).ok().flatten().map(|p| p.cast())
}
pub(crate) fn values_relation(
    copy: *mut sift_abi::PgNode,
    rt: *mut sift_abi::PgNode,
    vl: *mut sift_abi::PgNode,
    index: i64,
) -> Result<(), sift_host::SiftError> {
    let vr = pg::make_or_copy(2, core::ptr::null_mut())?;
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
pub(crate) fn copy_values(
    pp: crate::plan::pb::cte::PlannerParams,
    alt_snap: *mut sift_abi::PgNode,
    plan_cx: *mut sift_abi::HostMemCtx,
    caller_cx: *mut sift_abi::HostMemCtx,
    plain: *const sift_abi::PgNode,
    rewritten: *const sift_pg_sys::pg::PlannedStmt,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default();
    ap.set_p_slice(
        0,
        &[
            pp.parse,
            pp.query_string.cast_mut(),
            pp.bound_params,
            alt_snap,
            plan_cx.cast(),
            caller_cx.cast(),
            plain.cast_mut(),
            rewritten as *mut sift_abi::PgNode,
        ],
    );
    ap.kind = pp.cursor_options as i64;
    Ok(op_d(3, 3, ap)?.query.cast())
}
pub(crate) fn competing_index(
    root: *mut sift_abi::PgNode,
    relation: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    sift_plan_ir::cte::policy_driver::run_fact_has_competing_index(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(root.cast()),
        crate::plan::bridge::pg_ast::from_ptr(relation.cast()),
    )
}
pub(crate) fn local_walk(
    query: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>,
    walk: *mut sift_abi::PgNode,
    filters: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let lw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    fd_set_ptr(lw, FD_CTEWALK_MEMO, walk);
    fd_set_ptr(lw, FD_CTEWALK_JOIN_ORIGINS, filters);
    fd_set(lw, FD_CTEWALK_SHARE_LATERAL, 1);
    fd_set_ptr(lw, FD_CTEWALK_KEEP_MATERIALIZED, km);
    Ok(lw)
}
pub(crate) fn store_cost(
    query: *mut sift_abi::PgNode,
    walk: *mut sift_abi::PgNode,
) -> Result<f64, sift_host::SiftError> {
    // SAFETY: `query` is null or a live `PlannedStmt` and `FD_CTEWALK_SHARED_LATERAL_NAMES` is a live string list.
    let (q_r, names) = unsafe {
        (
            sift_pg_base::pg::borrow::PgRef::from_raw(query),
            sift_pg_base::pg::borrow::PgListRef::from_raw(fd_ptr(walk, FD_CTEWALK_SHARED_LATERAL_NAMES).cast()),
        )
    };
    sift_cte_tuplestore_cost(q_r, names)
}
pub(crate) fn union_budget(query: *mut sift_abi::PgNode) -> Result<(bool, i32), sift_host::SiftError> {
    let mut ma: c_int = 0;
    let allowed = crate::plan::host::invoke::bool_ptr_ptr(
        sift_agg_union_buckets_rewrite as *mut sift_abi::PgNode,
        query,
        (&raw mut ma).cast(),
    )? != 0;
    Ok((allowed, ma))
}
pub(crate) fn has_row_marks(query: *const sift_pg_sys::pg::Query) -> bool {
    fd_get(query.cast(), FD_QUERY_ROWMARKS) != 0
}
pub(crate) fn prepare_proof(
    ow: *mut sift_abi::PgNode,
    cte: *mut sift_abi::PgNode,
    wk: *mut sift_abi::PgNode,
    mark_dimensions: bool,
) -> Result<bool, sift_host::SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks {
        query: ow.cast(),
        sql: cte.cast(),
        statement: wk.cast(),
        ..Default::default()
    };
    if op_d(3, 4, ap)?.action == 0
        || crate::plan::host::client::contains_ptr(field_pointer(wk, FD_CTEWALK_KEEP_MATERIALIZED).cast(), cte) != 0
    {
        return Ok(false);
    }
    let _oc = scan::enter_proof_cx_rs(wk)?;
    let top = fd_ptr(wk, FD_CTEWALK_TOP);
    let sq = fd_ptr(wk, FD_CTEWALK_SAFE_QUERIES);
    let fc = fd_ptr(wk, FD_CTEWALK_FOLDED_CACHE);
    let kd = u64::from(sift_plan_ir::cte::scope_driver::run_cte_quiet_dimension(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(cte.cast()),
        crate::plan::bridge::pg_ast::from_ptr(top.cast()),
        crate::plan::bridge::pg_ast::from_ptr(ow.cast()),
        crate::plan::bridge::pg_ast::from_ptr(sq.cast()),
        crate::plan::bridge::pg_ast::from_ptr(fc.cast()),
    )?);
    drop(_oc);
    if kd == 0 {
        return Ok(false);
    }
    fd_set(wk, FD_CTEWALK_SCOPE_DIMENSIONS, 1);
    if mark_dimensions {
        if kd == 1 {
            fd_set(wk, FD_CTEWALK_PLAIN_DIMENSION, 1);
        }
        fd_set(cte, FD_COMMONTABLEEXPR_CTEMATERIALIZED, 2);
        fd_set(wk, FD_CTEWALK_FOUND, (fd_get(wk, FD_CTEWALK_FOUND) as i64 + 1) as u64);
    }
    Ok(true)
}
pub(crate) fn end_proof(
    owner: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    scope_only: bool,
) -> Result<(), sift_host::SiftError> {
    let pcx = fd_ptr(w, FD_CTEWALK_PROOF_CX);
    let mm = fd_ptr(w, FD_CTEWALK_MEMO);
    let km = fd_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED);
    let hr = fd_ptr(w, FD_CTEWALK_HOIST_READS);
    let fr = fd_ptr(w, FD_CTEWALK_FENCE_RTES);
    if !pcx.is_null() {
        let _ = pg::delete_context(pcx)?;
    }
    fd_set_ptr(w, FD_CTEWALK_PROOF_CX, core::ptr::null_mut::<sift_abi::PgNode>());
    fd_set_ptr(w, FD_CTEWALK_FOLDED_CACHE, core::ptr::null_mut::<sift_abi::PgNode>());
    fd_set_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED, core::ptr::null_mut::<sift_abi::PgNode>());
    let wq = fd_ptr(mm, FD_SCANMEMO_WITH_QUERIES);
    let _ = pg::free_list(wq)?;
    fd_set_ptr(mm, FD_SCANMEMO_WITH_QUERIES, core::ptr::null_mut::<sift_abi::PgNode>());
    let _ = pg::free_list(km)?;
    if !scope_only {
        let mut h: c_int = fd_get(w, FD_CTEWALK_HOISTED) as i32;
        // SAFETY: `owner`, `hr`, and `fr` are null or live planner nodes/lists.
        unsafe {
            let owner_r = sift_pg_base::pg::borrow::PgRef::from_raw(owner);
            for rd in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(hr.cast()) {
                let ow = sift_pg_base::pg::borrow::PgRef::from_raw(fd_ptr(rd, FD_CTEREAD_KEY_OWNER));
                let cte = sift_pg_base::pg::borrow::PgRef::from_raw(fd_ptr(rd, FD_CTEREAD_KEY_CTE));
                let deps = sift_pg_base::pg::borrow::PgRef::from_raw(fd_ptr(rd, FD_CTEREAD_DEPS));
                sift_cte_hoist_in_body_and_deps(owner_r, ow, cte, deps, &mut h)?;
            }
            fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
            let _ = pg::free_list(hr)?;
            fd_set_ptr(w, FD_CTEWALK_HOIST_READS, core::ptr::null_mut::<sift_abi::PgNode>());
            for item in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(fr.cast()) {
                sift_cte_wrap_rte_offset_zero(sift_pg_base::pg::borrow::PgRef::from_raw(item))?;
            }
        }
        let _ = pg::free_list(fr)?;
        fd_set_ptr(w, FD_CTEWALK_FENCE_RTES, core::ptr::null_mut::<sift_abi::PgNode>());
    }
    let ap = crate::plan::host::operations::ApPlanHooks { query: w.cast(), ..Default::default() };
    let _ = op_d(3, 5, ap)?;
    Ok(())
}
pub(crate) fn new_walk(walk: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let aw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
    fd_set_ptr(aw, FD_CTEWALK_MEMO, fd_ptr(walk, FD_CTEWALK_MEMO));
    Ok(aw)
}
pub fn plan_readers(
    params: crate::plan::pb::cte::PlannerParams,
    query: *mut sift_abi::PgNode,
    walk: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if fd_get(walk, FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
        sift_plan_ir::cte::join_pin_driver::run_tag_join_inputs(
            &mut crate::plan::bridge::pg_ast::PgCteHost,
            crate::plan::bridge::pg_ast::from_ptr(query.cast()),
            crate::plan::bridge::pg_ast::from_ptr(fd_ptr(walk, FD_CTEWALK_JOIN_ORIGINS).cast()),
        )?;
    }
    sift_plan_ir::cte::scan_driver::run_move_readers(
        &mut crate::plan::bridge::pg_ast::PgCteHost,
        crate::plan::bridge::pg_ast::from_ptr(query.cast()),
    )?;
    params.hybrid_plan(query)
}
