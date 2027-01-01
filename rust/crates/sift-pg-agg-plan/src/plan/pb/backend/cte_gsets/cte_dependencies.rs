use super::*;
use crate::pg::NodeOpt;
use crate::pg::externs::hash_destroy;
use crate::plan::cte::scan;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, read};
use crate::plan::host::pg;
use crate::plan::host::scope::run::CteKey;
use crate::plan::host::scope::run::hash_search;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, PgNode};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef, PgRefOpt};
use sift_pg_base::pg::externs::{hash_seq_init, hash_seq_search};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
use sift_plan_ir::cte::hoist_fences::DeferredFence;

type CxOpt<'a> = Option<PgRef<'a, HostMemCtx>>;

unsafe extern "C" {
    fn sift_ap_adaptive_plan(
        parse: *mut sys::Query,
        sql: *const core::ffi::c_char,
        cursor_options: c_int,
        params: sys::ParamListInfo,
        snapshot: *const sys::Query,
        plan_cx: sys::MemoryContext,
        caller_cx: sys::MemoryContext,
        plain: *const sys::PlannedStmt,
        rewritten: *const sys::PlannedStmt,
        out: &mut *mut sys::PlannedStmt,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) struct WalkFlags {
    pub(crate) fences: i64,
    pub(crate) skipped: i64,
    pub(crate) hits: i64,
    pub(crate) flags: u64,
}
pub(crate) fn walk_flags(walk: NodeOpt<'_>) -> WalkFlags {
    let walk = walk.as_ptr();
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
    fences: &[DeferredFence<crate::pg::NodeOpt<'_>>],
    walk: NodeOpt<'a>,
    predicates: NodeOpt<'a>,
    partial: bool,
) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let mut pq = predicates.as_ptr();
    sift_cte_wrap_deferred_fences(fences, walk)?;
    if partial {
        sift_cte_tag_deferred_fences(fences, walk);
        pq = pg::ast_copy(pq)?;
        sift_cte_restore_deferred_fences(fences);
    }
    let _ = pg::bms_free(walk.as_ptr())?;
    // SAFETY: `pq` is null or a live copied `Query`.
    Ok(unsafe { PgRef::from_raw(pq) })
}
pub(crate) fn deferred_fences<'a>(
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
) -> Result<(NodeOpt<'a>, Vec<DeferredFence<NodeOpt<'a>>>), sift_host::SiftError> {
    let walk_p = walk.as_ptr();
    let df = fd_ptr(walk_p, FD_CTEWALK_DEFERRED_FENCE_RTES);
    // SAFETY: `df` is null or a live PG node list from `walk`.
    unsafe {
        let fences = sift_cte_collect_deferred_fences(query, PgRef::from_raw(df))?;
        let _ = pg::free_list(df)?;
        fd_set_ptr(walk_p, FD_CTEWALK_DEFERRED_FENCE_RTES, ptr::null_mut::<PgNode>());
        let q = if !fences.is_empty() {
            sift_cte_tag_deferred_fences(&fences, None);
            let cp = pg::ast_copy(query.as_ptr())?;
            sift_cte_restore_deferred_fences(&fences);
            PgRef::from_raw(cp)
        } else {
            query
        };
        Ok((q, fences))
    }
}
pub(crate) fn join_order(
    plain: NodeOpt<'_>,
    trial: NodeOpt<'_>,
    walk: NodeOpt<'_>,
    swapped: bool,
) -> Result<bool, sift_host::SiftError> {
    use crate::plan::cte::{join_order::JoinPlans, leaf::JoinOriginsRs};
    let origins = fd_ptr(walk.as_ptr(), FD_CTEWALK_JOIN_ORIGINS).cast::<JoinOriginsRs<'_>>();
    let Some(origins) = (unsafe { origins.as_ref() }) else { return Ok(false) };
    sift_plan_ir::cte::join_order_driver::run_join_orders_match(&mut JoinPlans(origins), plain, trial, swapped)
}
pub(crate) fn union_safe(query: NodeOpt<'_>, walk: NodeOpt<'_>, plain: bool) -> bool {
    let (qr, rels) = unsafe {
        (
            PgRef::from_raw(query.as_ptr().cast()),
            PgOidList::from_raw(fd_ptr(walk.as_ptr(), FD_CTEWALK_UNION_RAISING_RELS).cast()),
        )
    };
    crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe(qr, rels, plain)
}
pub(crate) fn tag_inputs(query: NodeOpt<'_>, walk: NodeOpt<'_>) -> Result<(), sift_host::SiftError> {
    sift_cte_tag_join_inputs(query, child(walk, FD_CTEWALK_JOIN_ORIGINS))
}
pub(crate) fn reader_context<'a>(parent: CxOpt<'a>, name: &'static CStr) -> Result<CxOpt<'a>, sift_host::SiftError> {
    let cx = pg::create_context(parent.as_ptr().cast(), name.as_ptr().cast_mut().cast())?.cast();
    // SAFETY: `cx` is a newly created live PostgreSQL memory context.
    Ok(unsafe { PgRef::from_raw(cx) })
}
pub(crate) fn prepare_filters(query: NodeOpt<'_>, walk: NodeOpt<'_>) -> Result<(), sift_host::SiftError> {
    let walk = walk.as_ptr();
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    fd_set_ptr(walk, FD_CTEWALK_KEEP_MATERIALIZED, km);
    let (collapsed, raising_rels, exact) = crate::plan::rewrites::union_collapse::union_cte_collapse(query)?;
    fd_set_ptr(walk, FD_CTEWALK_UNION_RAISING_RELS, raising_rels.as_ptr());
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
    let (copy, rt, vl) = (copy.as_ptr(), rt.as_ptr(), vl.as_ptr());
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
    rewritten: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let (parse, bound_params) = (pp.parse.as_ptr(), pp.bound_params.as_ptr());
    let sql = pp.query_string.map_or(ptr::null(), |s| s.as_ptr());
    let mut plan = ptr::null_mut();
    // SAFETY: the planner hook gave the query, and the caller the contexts and snapshots.
    unsafe {
        host_result!(sift_ap_adaptive_plan(
            parse.cast(),
            sql,
            pp.cursor_options as c_int,
            bound_params.cast(),
            alt_snap.as_ptr().cast(),
            plan_cx.as_ptr().cast(),
            caller_cx.as_ptr().cast(),
            plain.as_ptr().cast(),
            rewritten.as_ptr().cast(),
            &mut plan,
        ))
    }?;
    // SAFETY: `plan` is null or a live `PlannedStmt`.
    Ok(unsafe { PgRef::from_raw(plan.cast()) })
}
pub(crate) fn local_walk<'a>(
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
    filters: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let lw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    fd_set_ptr(lw, FD_CTEWALK_MEMO, walk.as_ptr());
    fd_set_ptr(lw, FD_CTEWALK_JOIN_ORIGINS, filters.as_ptr());
    fd_set(lw, FD_CTEWALK_SHARE_LATERAL, 1);
    fd_set_ptr(lw, FD_CTEWALK_KEEP_MATERIALIZED, km);
    // SAFETY: `lw` is a newly allocated `CteWalk`.
    Ok(unsafe { PgRef::from_raw(lw) })
}
pub(crate) fn store_cost(query: NodeOpt<'_>, walk: NodeOpt<'_>) -> Result<f64, sift_host::SiftError> {
    // SAFETY: `FD_CTEWALK_SHARED_LATERAL_NAMES` is a live string list on `walk`.
    let names = unsafe { PgListRef::from_raw(fd_ptr(walk.as_ptr(), FD_CTEWALK_SHARED_LATERAL_NAMES).cast()) };
    sift_cte_tuplestore_cost(query, names)
}
pub(crate) fn union_budget(query: NodeOpt<'_>) -> Result<(bool, i32), sift_host::SiftError> {
    let mut ma: c_int = 0;
    let allowed = crate::plan::host::invoke::bool_ptr_ptr(
        sift_agg_union_buckets_rewrite as *mut PgNode,
        query.as_ptr(),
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
    let (ow_p, cte_p, wk_p) = (ow.as_ptr(), cte.as_ptr(), wk.as_ptr());
    if !cte_was_read(wk_p, ow_p, cte_p)?
        || crate::plan::host::client::contains_ptr(field_pointer(wk_p, FD_CTEWALK_KEEP_MATERIALIZED).cast(), cte_p) != 0
    {
        return Ok(false);
    }
    let _oc = scan::enter_proof_cx_rs(wk_p)?;

    let kd = sift_plan_ir::cte::scope_driver::run_cte_quiet_dimension(
        &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
        cte,
        child(wk, FD_CTEWALK_TOP),
        ow,
        child(wk, FD_CTEWALK_SAFE_QUERIES),
        child(wk, FD_CTEWALK_FOLDED_CACHE),
    )?;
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
    let walk = w;
    let w = w.as_ptr();
    let pcx = fd_ptr(w, FD_CTEWALK_PROOF_CX);
    let mm = fd_ptr(w, FD_CTEWALK_MEMO);
    let km = fd_ptr(w, FD_CTEWALK_KEEP_MATERIALIZED);
    let hr = child(walk, FD_CTEWALK_HOIST_READS);
    let fr = child(walk, FD_CTEWALK_FENCE_RTES);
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
        for rd in crate::plan::cte::leaf::node_list(hr).iter() {
            sift_cte_hoist_in_body_and_deps(
                owner,
                child(rd, FD_CTEREAD_KEY_OWNER),
                child(rd, FD_CTEREAD_KEY_CTE),
                child(rd, FD_CTEREAD_DEPS),
                &mut h,
            )?;
        }
        fd_set(w, FD_CTEWALK_HOISTED, h as i64 as u64);
        let _ = pg::free_list(hr.as_ptr())?;
        fd_set_ptr(w, FD_CTEWALK_HOIST_READS, ptr::null_mut::<PgNode>());
        for item in crate::plan::cte::leaf::node_list(fr).iter() {
            sift_cte_wrap_rte_offset_zero(item)?;
        }
        let _ = pg::free_list(fr.as_ptr())?;
        fd_set_ptr(w, FD_CTEWALK_FENCE_RTES, ptr::null_mut::<PgNode>());
    }
    drop_cte_memo(w)
}
/// Whether the walk noted a read of `cte` from `owner`.
fn cte_was_read(walk: *mut PgNode, owner: *mut PgNode, cte: *mut PgNode) -> Result<bool, SiftError> {
    let ctes = fd_ptr(field_pointer(walk, FD_CTEWALK_MEMO), FD_SCANMEMO_CTES);
    let key = CteKey { owner: owner.cast_const().cast(), cte: cte.cast_const().cast() };
    let find = sys::HASHACTION::HASH_FIND;
    // SAFETY: `ctes` is the live table of the reads of the walk.
    let found = unsafe {
        pg_try_call(|| hash_search(ctes.cast(), (&raw const key).cast(), find, ptr::null_mut()).cast::<PgNode>())
    }?;
    Ok(!found.is_null())
}
fn drop_cte_memo(walk: *mut PgNode) -> Result<(), SiftError> {
    let memo = field_pointer(walk, FD_CTEWALK_MEMO);
    let ctes = fd_ptr(memo, FD_SCANMEMO_CTES);
    let names = fd_ptr(memo, FD_SCANMEMO_NAMES);
    if ctes.is_null() {
        return Ok(());
    }
    let mut scan = [0u64; 8];
    // SAFETY: the table of the reads is live until it is destroyed below.
    unsafe {
        pg_try_call(|| {
            hash_seq_init(scan.as_mut_ptr().cast(), ctes.cast());
            loop {
                let read = hash_seq_search(scan.as_mut_ptr().cast()).cast::<PgNode>();
                if read.is_null() {
                    break;
                }
                let index = fd_ptr(read, FD_CTEREAD_BODY_COPY_INDEX);
                if !index.is_null() {
                    sift_pg_base::pg::externs::list_free(fd_ptr(read, FD_CTEREAD_BODY_COPIES).cast());
                    hash_destroy(index.cast());
                }
            }
            hash_destroy(ctes.cast());
            hash_destroy(names.cast());
        })
    }?;
    fd_set_ptr(memo, FD_SCANMEMO_CTES, ptr::null_mut::<PgNode>());
    fd_set_ptr(memo, FD_SCANMEMO_NAMES, ptr::null_mut::<PgNode>());
    Ok(())
}
pub(crate) fn new_walk<'a>(walk: NodeOpt<'a>) -> Result<NodeOpt<'a>, sift_host::SiftError> {
    let aw = pg::alloc_zero(struct_size(SZ_CTEWALK))?;
    fd_set_ptr(aw, FD_CTEWALK_MEMO, fd_ptr(walk.as_ptr(), FD_CTEWALK_MEMO));
    // SAFETY: `aw` is a newly allocated `CteWalk`.
    Ok(unsafe { PgRef::from_raw(aw) })
}
pub fn plan_readers<'a>(
    params: crate::plan::pb::cte::PlannerParams<'a>,
    query: NodeOpt<'a>,
    walk: NodeOpt<'a>,
) -> Result<NodeOpt<'a>, SiftError> {
    if fd_get(walk.as_ptr(), FD_CTEWALK_FULL_JOIN_ORDER_NEEDED) != 0 {
        tag_inputs(query, walk)?;
    }
    super::move_readers(query)?;
    params.hybrid_plan(query)
}
