use super::*;
use crate::pg::externs::hash_destroy;
use crate::pg::{NodeOpt, planner_list, planner_node};
use crate::plan::cte::scan;

use crate::plan::host::pg;
use crate::plan::host::scope::run::CteKey;
use crate::plan::host::scope::run::hash_search;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, PgNode, SiftErrBuf, SiftStatus};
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

use sift_pg_base::zero::FromZeros;
impl CCteWalk {
    pub(crate) fn alternate(&self) -> Self {
        Self { memo: self.memo, ..Self::new_zeroed() }
    }
    pub(crate) fn can_adapt(&self, unfenced: bool, forced: bool) -> bool {
        self.union_collapsed && unfenced && !self.full_join_order_needed && self.union_raising_rels.is_null() && !forced
    }
    pub(crate) fn bounded_union(&self) -> bool {
        self.union_exact_bounded && self.union_raising_rels.is_null()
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
    state: &mut CCteWalk,
) -> Result<(NodeOpt<'a>, Vec<DeferredFence<NodeOpt<'a>>>), sift_host::SiftError> {
    let df = state.deferred_fence_rtes;
    // SAFETY: `df` is null or a live PG node list from `walk`.
    unsafe {
        let fences = sift_cte_collect_deferred_fences(query, PgRef::from_raw(df))?;
        let _ = pg::free_list(df)?;
        state.deferred_fence_rtes = ptr::null_mut();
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
    walk: &CCteWalk,
    swapped: bool,
) -> Result<bool, sift_host::SiftError> {
    use crate::plan::cte::{join_order::JoinPlans, leaf::JoinOriginsRs};
    let origins = walk.join_origins.cast::<JoinOriginsRs<'_>>();
    let Some(origins) = (unsafe { origins.as_ref() }) else { return Ok(false) };
    sift_plan_ir::cte::join_order_driver::run_join_orders_match(&mut JoinPlans(origins), plain, trial, swapped)
}
pub(crate) fn union_safe(query: NodeOpt<'_>, walk: &CCteWalk, plain: bool) -> bool {
    let qr = crate::plan::fields::typed(query);
    let rels = unsafe { PgOidList::from_raw(walk.union_raising_rels.cast()) };
    crate::plan::rewrites::union_collapse::sift_agg_union_scans_safe(qr, rels, plain)
}
pub(crate) fn tag_inputs(query: NodeOpt<'_>, walk: &CCteWalk) -> Result<(), sift_host::SiftError> {
    sift_cte_tag_join_inputs(query, unsafe { PgRef::from_raw(walk.join_origins) })
}
pub(crate) fn reader_context<'a>(parent: CxOpt<'a>, name: &'static CStr) -> Result<CxOpt<'a>, sift_host::SiftError> {
    let cx = pg::create_context(parent.as_ptr().cast(), name.as_ptr().cast_mut().cast())?.cast();
    // SAFETY: `cx` is a newly created live PostgreSQL memory context.
    Ok(unsafe { PgRef::from_raw(cx) })
}
pub(crate) fn prepare_filters(query: NodeOpt<'_>, state: &mut CCteWalk) -> Result<(), sift_host::SiftError> {
    let km = crate::plan::cte::exports::prepare_filters_impl(query, true)?;
    state.keep_materialized = km;
    let (collapsed, raising_rels, exact) = crate::plan::rewrites::union_collapse::union_cte_collapse(query)?;
    state.union_raising_rels = raising_rels.as_ptr().cast();
    state.union_exact_bounded = exact;
    state.union_collapsed = collapsed;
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
    let table = crate::plan::fields::required::<sys::Query>(copy)?.rtable();
    let entry = crate::plan::fields::required::<sys::RangeTblEntry>(rt)?;
    let vr = pg::make_or_copy(2, ptr::null_mut())?;
    set_fields!(
        vr,
        RangeTblEntry,
        rtekind = sys::RTEKind::RTE_VALUES,
        values_lists = vl.as_ptr().cast(),
        coltypes = pg::ast_copy(entry.coltypes().as_ptr().cast())?.cast(),
        coltypmods = pg::ast_copy(entry.coltypmods().as_ptr().cast())?.cast(),
        colcollations = pg::ast_copy(entry.colcollations().as_ptr().cast())?.cast(),
        alias = pg::ast_copy(entry.alias().as_ptr().cast())?.cast(),
        eref = pg::ast_copy(entry.eref().as_ptr().cast())?.cast(),
        inFromCl = entry.in_from_cl()
    );
    crate::plan::host::client::list_replace(planner_list(&table.as_ptr().cast()), index, planner_node(&vr.cast()))?;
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
pub(crate) fn local_walk(
    query: NodeOpt<'_>,
    memo: NodeOpt<'_>,
    origins: NodeOpt<'_>,
) -> Result<CCteWalk, sift_host::SiftError> {
    Ok(CCteWalk {
        memo: memo.as_ptr().cast(),
        join_origins: origins.as_ptr(),
        share_lateral: true,
        keep_materialized: crate::plan::cte::exports::prepare_filters_impl(query, true)?,
        ..CCteWalk::new_zeroed()
    })
}
pub(crate) fn store_cost(query: NodeOpt<'_>, walk: &CCteWalk) -> Result<f64, sift_host::SiftError> {
    let names = unsafe { PgListRef::from_raw(walk.shared_lateral_names.cast()) };
    sift_cte_tuplestore_cost(query, names)
}
pub(crate) fn union_budget(query: NodeOpt<'_>) -> Result<(bool, i32), sift_host::SiftError> {
    sift_agg_union_buckets_rewrite(query)
}
pub(crate) fn prepare_proof(
    ow: NodeOpt<'_>,
    cte: NodeOpt<'_>,
    state: &mut CCteWalk,
    mark_dimensions: bool,
) -> Result<bool, sift_host::SiftError> {
    let cte_p = cte.as_ptr();
    if !cte_was_read(state, ow, cte)?
        || crate::plan::host::client::contains_ptr(
            crate::pg::planner_list(&state.keep_materialized.cast()),
            crate::pg::planner_node(&cte_p.cast()),
        ) != 0
    {
        return Ok(false);
    }
    let _oc = scan::enter_proof_cx_rs(state)?;

    let kd = sift_plan_ir::cte::scope_driver::run_cte_quiet_dimension(
        &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
        cte,
        unsafe { PgRef::from_raw(state.top) },
        ow,
        unsafe { PgRef::from_raw(state.safe_queries) },
        unsafe { PgRef::from_raw(state.folded_cache) },
    )?;
    drop(_oc);
    if kd == 0 {
        return Ok(false);
    }

    state.scope_dimensions = true;
    if mark_dimensions {
        if kd == 1 {
            state.plain_dimension = true;
        }
        set_fields!(cte_p, CommonTableExpr, ctematerialized = pg_type::CTEMaterialize(2 as _));
        state.found += 1;
    }
    Ok(true)
}
pub(crate) fn end_proof(
    owner: NodeOpt<'_>,
    state: &mut CCteWalk,
    scope_only: bool,
) -> Result<(), sift_host::SiftError> {
    let memo = unsafe { &mut *state.memo };
    if !state.proof_cx.is_null() {
        pg::delete_context(state.proof_cx.cast())?;
    }
    state.proof_cx = ptr::null_mut();
    state.folded_cache = ptr::null_mut();
    pg::free_list(memo.with_queries)?;
    memo.with_queries = ptr::null_mut();
    pg::free_list(state.keep_materialized)?;
    state.keep_materialized = ptr::null_mut();
    if !scope_only {
        for rd in crate::plan::host::client::list_ptrs(state.hoist_reads) {
            let read = unsafe { &*rd.cast::<CteRead>() };
            sift_cte_hoist_in_body_and_deps(
                owner,
                unsafe { PgRef::from_raw(read.key_owner) },
                unsafe { PgRef::from_raw(read.key_cte) },
                unsafe { PgRef::from_raw(read.deps) },
                &mut state.hoisted,
            )?;
        }
        pg::free_list(state.hoist_reads)?;
        state.hoist_reads = ptr::null_mut();
        for item in crate::plan::host::client::list_ptrs(state.fence_rtes) {
            sift_cte_wrap_rte_offset_zero(unsafe { PgRef::from_raw(item) })?;
        }
        pg::free_list(state.fence_rtes)?;
        state.fence_rtes = ptr::null_mut();
    }
    drop_cte_memo(memo)
}
/// Whether the walk noted a read of `cte` from `owner`.
fn cte_was_read(walk: &CCteWalk, owner: NodeOpt<'_>, cte: NodeOpt<'_>) -> Result<bool, SiftError> {
    let ctes = unsafe { (*walk.memo).ctes };
    let key = CteKey { owner: owner.as_ptr().cast(), cte: cte.as_ptr().cast() };
    let find = sys::HASHACTION::HASH_FIND;
    // SAFETY: `ctes` is the live table of the reads of the walk.
    let found = unsafe {
        pg_try_call(|| hash_search(ctes.cast(), (&raw const key).cast(), find, ptr::null_mut()).cast::<PgNode>())
    }?;
    Ok(!found.is_null())
}
fn drop_cte_memo(memo: &mut crate::plan::ir::emit::CScanMemo) -> Result<(), SiftError> {
    let ctes = memo.ctes;
    let names = memo.names;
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
                let read = &*read.cast::<CteRead>();
                let index = read.body_copy_index;
                if !index.is_null() {
                    sift_pg_base::pg::externs::list_free(read.body_copies.cast());
                    hash_destroy(index.cast());
                }
            }
            hash_destroy(ctes.cast());
            hash_destroy(names.cast());
        })
    }?;
    memo.ctes = ptr::null_mut();
    memo.names = ptr::null_mut();
    Ok(())
}
pub fn plan_readers<'a>(
    params: crate::plan::pb::cte::PlannerParams<'a>,
    query: NodeOpt<'a>,
    walk: &CCteWalk,
) -> Result<NodeOpt<'a>, SiftError> {
    if walk.full_join_order_needed {
        tag_inputs(query, walk)?;
    }
    super::move_readers(query)?;
    params.hybrid_plan(query)
}
use crate::plan::fields::set_fields;

use sift_pg_sys::pg as pg_type;
