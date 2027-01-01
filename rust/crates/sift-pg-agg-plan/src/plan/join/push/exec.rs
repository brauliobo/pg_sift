use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use crate::hooks::{sift_agg_explain_scan_stats, sift_mem_end, sift_mem_init_sub, sift_mem_used};
use crate::pg::{node_ptr, node_raw, opt_abi, planner_list, planner_node};
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::abi::star::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::join::lookup_found::explain_lookup_reads;
use crate::plan::join::pg::ScanOutput;
use crate::plan::join::pg::{
    JoinScanStep, list_append, mcxt_delete, mcxt_reset, pg_drop_owned_slot, pg_own_box, pg_var_info, u64_p,
};
use crate::plan::join::search::exports::{child_resno, child_targets};
use crate::plan::scope::pg::store;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use crate::plan::scope::route_plan::{build_route, explain_route};
use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_cost::join_push::{PushKeyCollector, push_scan_chunk_plan};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCol;
use sift_pg_agg_abi::agg::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::executor::Executor;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
pub fn push_plan_path<'pg>(
    root_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    _rel: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    best_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    tlist_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
    _clauses: PgListRef<'pg, sift_pg_sys::pg::Node>,
    custom_plans_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let root: *mut PgNode = root_r.as_ptr().cast();
    let tlist: *mut PgNode = tlist_r.as_ptr().cast();
    let custom_plans: *mut PgNode = custom_plans_r.as_ptr().cast();
    unsafe {
        let (_, bp) = join_host::ext::tail::custom_path(best_r)?;
        let cpriv = bp.custom_private().map_or(ptr::null_mut(), |n| n.as_ptr().cast::<PgNode>());
        let flags = u64::from(bp.flags());
        let spec_pack = client::list_node(cpriv.cast(), 0).cast::<PgNode>();
        let scan_tlist = client::list_node(cpriv.cast(), 1).cast::<PgNode>();
        let having = client::list_node(cpriv.cast(), 2).cast::<PgNode>();
        let join = client::list_node(cpriv.cast(), 3).cast::<PgNode>();
        let spec_ptr = crate::ile::host_spec::unpack_spec(planner_list(&spec_pack.cast()), None)?.as_ptr();
        let dim_var = client::list_node(join.cast(), 1).cast::<PgNode>();
        let dv = pg_var_info(planner_node(&dim_var.cast()))?;
        let resno = child_resno(child_targets(custom_plans_r, 0)?, dv.0, dv.1);
        if resno == 0 {
            return Err(SiftError::invariant("sift: the small side of the join does not give its join column"));
        }
        let rw_tl = crate::plan::host::scope::summary::vn_rewrite_tlist_opts(PgRef::from_raw(tlist))?;
        let rw_qual = crate::plan::host::scope::summary::vn_rewrite_aggs_opts(PgRef::from_raw(having.cast()))?;
        let join_meta = join_host::complex::make_list(&[
            client::list_node(join.cast(), 0) as usize as u64,
            join_host::make_integer(resno as i64 as u64)?,
            join_host::make_integer(u64::from(dv.2))?,
        ])?
        .as_ptr()
        .cast::<PgNode>();
        let cs_priv = join_host::complex::make_list(&[
            u64_p(spec_pack),
            u64_p(join_meta),
            u64_p(client::list_node(join.cast(), 2)),
        ])?
        .as_ptr()
        .cast::<PgNode>();
        let sp = &*spec_ptr;
        let mut custom_exprs = ptr::null_mut::<PgNode>();
        crate::plan::rewrites::path_build::spec_collect_params_impl(sp, &mut |v| {
            custom_exprs = node_raw(crate::plan::bridge::pg::lappend(
                PgListRef::from_raw(custom_exprs.cast()),
                u64_p(v.as_ptr()),
            )?);
            Ok(())
        })?;
        let plan = join_host::complex::tail::custom_scan_plan(
            3,
            planner_list(&rw_tl.as_ptr().cast()),
            planner_list(&rw_qual.as_ptr().cast()),
            flags,
            planner_list(&custom_plans.cast()),
            planner_list(&scan_tlist.cast()),
            planner_list(&cs_priv.cast()),
            u64_p(custom_exprs),
        )?
        .as_ptr()
        .cast::<PgNode>();
        join_host::complex::tail::register_relation_oid(planner_node(&root), u64::from(sp.relid))?;
        if !sp.route.is_null() {
            let summary_oid = (*sp.route.cast::<CSiftAggScopeRoute>()).summary_oid;
            if summary_oid != 0 {
                join_host::complex::tail::register_relation_oid(planner_node(&root), u64::from(summary_oid))?;
            }
        }
        Ok({ PgRef::from_raw(plan) })
    }
}
pub(crate) struct PushState {
    own_slot: *mut PgNode,
    spec: *mut PgNode,
    key: *mut PgNode,
    resno: i32,
    elemtype: u32,
    scope_key: *mut PgNode,
    pub(super) ops: *mut PgNode,
    pub(super) heap: *mut PgNode,
    pub(super) index: *mut PgNode,
    gcx: *mut PgNode,
    pub(super) group: *mut PgNode,
    order: *mut PgNode,
    pub(super) stats: CSiftAggScanStats,
    nvalues: i32,
    ran: bool,
    semi: bool,
}
fn push_state_ptr(node: PgRef<'_, sys::Node>) -> Result<PgRef<'_, PushState>, SiftError> {
    let raw = join_host::structs::tail::update_state(planner_node(&node.as_ptr().cast()), None, 0)?[2];
    unsafe { PgRef::from_raw(raw.cast()) }.ok_or_else(|| SiftError::invariant("sift: missing PushState"))
}
fn push_begin(
    node_r: PgRef<'_, sift_pg_sys::pg::Node>,
    estate_r: PgRef<'_, sift_pg_sys::pg::Node>,
    eflags: c_int,
) -> Result<(), SiftError> {
    let node: *mut PgNode = node_r.as_ptr().cast();
    let estate: *mut PgNode = estate_r.as_ptr().cast();
    unsafe {
        let cs = join_host::structs::tail::plan_state(PgRef::from_raw(node.cast()))?.1.as_ptr();
        let cs80 = join_host::structs::tail::scan(PgRef::from_raw(cs.cast()))?;
        let custom_plans = cs80.2.as_ptr();
        let cpriv = cs80.3.as_ptr();
        let e86 = join_host::structs::tail::executor(PgRef::from_raw(estate.cast()), 0)?;
        let qcx = e86.0.as_ptr().cast();
        let snap = e86.1.as_ptr().cast::<sift_abi::HostSnap>();
        let param_info = e86.2.as_ptr();
        let spec = crate::ile::host_spec::unpack_spec(
            planner_list(&client::list_node(cpriv.cast(), 0).cast()),
            PgRef::from_raw(param_info.cast()),
        )?
        .as_ptr();
        sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_exec_begin(spec.cast(), node.cast()))?;
        let join = client::list_node(cpriv.cast(), 1).cast::<PgNode>();
        let key = client::list_node(join.cast(), 0).cast::<PgNode>();
        let resno = crate::plan::host::inspect::integer_value(planner_node(&(client::list_node(join.cast(), 1)).cast()))
            as i64 as i32;
        let elemtype =
            crate::plan::host::inspect::integer_value(planner_node(&(client::list_node(join.cast(), 2)).cast())) as u32;
        let semi = join_host::boolean_value(PgRef::from_raw(client::list_node(cpriv.cast(), 2).cast()))? != 0;
        let (relid, is_table, route_keys) = {
            let sp = &*spec;
            let rk = if !sp.route.is_null() { (*sp.route.cast::<CSiftAggScopeRoute>()).keys } else { ptr::null_mut() };
            (sp.relid, sp.is_table, rk)
        };
        let scope_key =
            if !route_keys.is_null() { join_host::init_expr(route_keys.cast(), node)? } else { ptr::null_mut() };
        let ops = crate::plan::host::pg::store_ops(u64::from(relid), is_table)?;
        let (index, heap_oid) = if is_table {
            (None, u64::from(relid))
        } else {
            let index = crate::plan::host::pg::index_open(u64::from(relid), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            let index = sift_pg_base::pg::planner::live(index)?;
            (Some(index), join_host::structs::tail::relation_info(Some(index))?[2])
        };
        let heap = crate::plan::host::pg::table_open(heap_oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
            let source = index.map_or(heap, |i| i.as_ptr().cast()).cast::<sift_abi::HostRel>();
            crate::ile::keys_src::source_enter_impl(
                source.as_ref().ok_or_else(|| SiftError::invariant("push join has no relation"))?,
                is_table,
                snap.as_ref().ok_or_else(|| SiftError::invariant("push join has no snapshot"))?,
            )?;
        }
        let mut cps = 0u64;
        for child in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(custom_plans.cast()) {
            let ps = crate::plan::host::pg::init_node(child, estate, eflags as i64)?;
            cps = list_append(cps, u64_p(ps))?;
        }
        join_host::structs::tail::update_state(
            planner_node(&node.cast()),
            { PgRef::from_raw(node_ptr(cps).cast()) },
            1,
        )?[0];
        let stats: CSiftAggScanStats = FromZeros::new_zeroed();
        let (raw, own_slot) = pg_own_box(
            qcx,
            PushState {
                own_slot: ptr::null_mut(),
                spec: spec.cast(),
                key: key.cast(),
                resno,
                elemtype,
                scope_key,
                ops,
                heap,
                index: index.as_ptr().cast(),
                gcx: ptr::null_mut(),
                group: ptr::null_mut(),
                order: ptr::null_mut(),
                stats,
                nvalues: 0,
                ran: false,
                semi,
            },
        )?;
        (*raw).own_slot = own_slot.cast();
        join_host::structs::tail::update_state(planner_node(&node.cast()), { PgRef::from_raw(raw.cast()) }, 2)?[0];
        Ok(())
    }
}
fn small_side(
    node: PgRef<'_, sys::Node>,
    st: &PushState,
    mt: &mut CMemTracker,
    budget: u64,
) -> Result<(Vec<i64>, u64), SiftError> {
    let cps = join_host::structs::tail::update_state(planner_node(&node.as_ptr().cast()), None, 0)?[1];
    let child = client::list_node((cps).cast(), 0).cast::<PgNode>();
    let mut coll = PushKeyCollector::new(budget);
    join_host::ext::tail::count_small_side_visit()?;
    loop {
        let s = crate::plan::host::pg::proc_node(child.cast())?;
        crate::plan::host::pg::ast_check_stack()?;
        if !s.is_null.is_null() {
            break;
        }
        let g = crate::plan::host::pg::slot_attr(s.slot, st.resno as u64 as i64)?;
        if g.is_null == 0 {
            let k = join_host::ext::int_key(u64::from(st.elemtype), g.value)? as i64;
            if !coll.insert(k) {
                return Err(SiftError::limit(
                    "the join keys of the small side of a push exceed half of hash memory",
                    "Raise work_mem or hash_mem_multiplier.",
                ));
            }
        }
    }
    let (vals, used) = coll.finish();
    if !vals.is_empty() {
        let bytes = vals.len() * size_of::<i64>();
        let dst = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                join_host::ext::sift_mem_alloc(ptr::from_mut(mt).cast(), mt.root_cx.cast(), bytes)
            })?
        };
        unsafe { sift_pg_base::guard::copy_opt(vals.as_ptr(), dst.cast::<i64>(), vals.len()) };
    }
    Ok((vals.to_vec(), used))
}
fn push_scan(
    node_r: PgRef<'_, sift_pg_sys::pg::Node>,
    st: &mut PushState,
    snapshot: &sift_abi::HostSnap,
    mt: &mut CMemTracker,
    vals: &[i64],
    array: bool,
) -> Result<(), SiftError> {
    let fvar = join_host::boolean_argument(unsafe { PgRef::from_raw(st.key) });
    let fv = pg_var_info(planner_node(&fvar.as_ptr()))?;
    let mut weights: CSiftScopeWeights = FromZeros::new_zeroed();
    weights.col = CSiftAggCol { attno: i32::from(fv.1), typid: fv.2, ..FromZeros::new_zeroed() };
    weights.sorted = vals.as_ptr();
    weights.nsorted = vals.len() as u32;
    weights.byval = true;
    let mut spec: CSiftAggSpec = unsafe { *st.spec.cast::<CSiftAggSpec>() };
    if array {
        let q = crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&st.key)))?;
        let mut datums: Vec<u64> = Vec::with_capacity(vals.len());
        for &val in vals {
            datums.push(join_host::ext::int_key_datum(u64::from(st.elemtype), val as u64)?);
        }
        let ty = join_host::complex::type_layout(u64::from(st.elemtype))?;
        let ids = join_host::construct_array(
            datums.as_mut_ptr().cast(),
            vals.len() as u64,
            u64::from(st.elemtype),
            ty.0,
            ty.1,
            ty.2,
        )?;
        let arr_ty = crate::plan::host::pg::type_array(u64::from(st.elemtype) as u32)?;
        let cnode = join_host::make_const(arr_ty, (-1i32) as i64 as u64, u64_p(ids), 0)?.as_ptr().cast::<PgNode>();
        join_host::update_expression(
            unsafe { PgRef::from_raw(node_ptr(q).cast()) },
            unsafe { PgRef::from_raw(cnode.cast()) },
            1,
        )?[0];
        let quals = crate::plan::host::pg::copy_list(spec.indexqual.cast())?;
        spec.indexqual = crate::plan::host::pg::append(quals, crate::pg::node_ptr(q))?.cast();
    } else {
        spec.scope_weights = &weights;
    }
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_mem_assert_within(ptr::from_mut(mt).cast()))?;
    }
    #[cfg(not(feature = "testing"))]
    let _ = mt;
    super::fold::add_rows(st, &mut spec, node_r, snapshot)
}
fn push_run(
    node_r: PgRef<'_, sift_pg_sys::pg::Node>,
    st: &mut PushState,
    estate: &sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let node: *mut PgNode = node_r.as_ptr().cast();
    unsafe {
        let qcx = estate.memory().as_ptr().cast::<PgNode>();
        let snap = estate.snapshot();
        let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast());
        let slot = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?[0];
        let desc = crate::plan::host::pg::slot_info(slot, 0)?.desc;
        let budgets = join_host::ext::budgets(0)?;
        let budget = budgets[0] / 2;
        let work_budget = budgets[1];
        st.gcx =
            join_host::create_child_context(PgRef::from_raw(qcx), c"sift agg push groups")?.as_ptr().cast::<PgNode>();
        st.ran = true;
        let (route_ptr, is_unnest) = {
            let sp = &*st.spec.cast::<CSiftAggSpec>();
            let unnest = !sp.ext.is_null() && (*sp.ext).unnest;
            (sp.route.cast::<CSiftAggScopeRoute>(), unnest)
        };
        if !route_ptr.is_null() && !st.scope_key.is_null() {
            let (has_keys, summary_oid, ord) = {
                let r = &*route_ptr;
                (!r.keys.is_null(), r.summary_oid, r.ord)
            };
            if has_keys {
                let ecxt = join_host::structs::tail::plan_state(PgRef::from_raw(node.cast()))?.3.as_ptr();
                let router = build_route(
                    &*st.ops.cast(),
                    st.index.cast::<sift_abi::HostRel>().as_ref(),
                    summary_oid,
                    ord,
                    sift_pg_base::pg::planner::live(st.scope_key)?,
                    PgRef::from_raw(ecxt.cast()),
                    snap,
                    &*st.gcx.cast(),
                )?;
                (*route_ptr).router = router.map_or(ptr::null(), |r| r.as_ptr().cast());
                if let Some(router) = router {
                    let counts = store::router_counts(
                        st.ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref(),
                        &*router.as_ptr(),
                    )?;
                    ((*route_ptr).kept, (*route_ptr).total) = (counts.kept, counts.total);
                }
            }
        }
        let keys_cx = join_host::create_child_context(PgRef::from_raw(qcx), c"sift agg push keys")?
            .as_ptr()
            .cast::<PgNode>()
            .cast::<sift_abi::HostMemCtx>();
        let mut mt = CMemTracker::default();
        sift_mem_init_sub(&raw mut mt, c"agg_lookup".as_ptr(), keys_cx, true, budget as usize);
        let res = (|| -> Result<(), SiftError> {
            let (all_vals, used_keys) = small_side(node_r, st, &mut mt, budget)?;
            let n = all_vals.len() as i32;
            let mt_used = sift_mem_used(&raw mut mt) as u64;
            let (use_array, chunk) = push_scan_chunk_plan(n, budget, mt_used.max(used_keys), work_budget, is_unnest);
            st.nvalues = n;
            st.group = crate::plan::group::driver::lifecycle::group_new_run(
                &*st.spec.cast(),
                &*st.gcx.cast(),
                PgRef::from_raw(desc),
                budget,
                false,
            )?
            .as_ptr()
            .cast();
            let chunk_cx = join_host::create_child_context(PgRef::from_raw(mt.root_cx.cast()), c"sift agg push chunk")?
                .as_ptr()
                .cast::<PgNode>();
            let snapshot = || snap.ok_or_else(|| SiftError::invariant("push join has no snapshot"));
            if !use_array {
                let _mcxt_ch = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast());
                push_scan(node_r, st, snapshot()?, &mut mt, &all_vals, false)?;
            } else {
                for chunk_vals in all_vals.chunks(chunk.max(1) as usize) {
                    crate::plan::host::pg::ast_check_stack()?;
                    mcxt_reset(PgRef::from_raw(chunk_cx.cast()))?;
                    let _mcxt_ch = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast());
                    push_scan(node_r, st, snapshot()?, &mut mt, chunk_vals, true)?;
                }
            }
            Ok(())
        })();
        sift_mem_end(&raw mut mt);
        if res.is_ok() {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_group_finish(st.group.cast()))?;
        }
        res
    }
}
pub(crate) fn cb_push_group_next(st: &PushState, slot: PgRef<'_, sys::Node>) -> Result<u64, SiftError> {
    let s3 = crate::plan::host::pg::slot_info(slot.as_ptr().cast(), 0)?;
    Ok(u64::from(unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            join_host::ext::sift_agg_group_next(st.group.cast(), s3.values.cast(), s3.nulls.cast())
        })?
    }))
}
unsafe extern "C" fn push_group_next(ctx: *mut core::ffi::c_void, slot: *mut core::ffi::c_void) -> bool {
    crate::plan::join::pg::pg_call_ret(false, || unsafe {
        cb_push_group_next(&*ctx.cast(), sift_pg_base::pg::planner::live(slot)?).map(|v| v != 0)
    })
}
fn push_next(node_r: PgRef<'_, sys::Node>) -> Result<Option<PgRef<'_, PgNode>>, SiftError> {
    let node: *mut PgNode = node_r.as_ptr().cast();
    unsafe {
        let st_ptr = push_state_ptr(node_r)?;
        let st = &mut *st_ptr.as_ptr();
        let slot = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?[0];
        let ps82 = join_host::structs::tail::plan_state(PgRef::from_raw(node.cast()))?;
        let estate = ps82.2.as_ptr();
        let ecxt = u64_p(ps82.3.as_ptr());
        if !st.ran {
            if let Some(estate_r) = estate.cast::<sift_abi::PgExecutorState>().as_ref() {
                push_run(node_r, st, estate_r)?;
            }
        }
        let nord = (*st.spec.cast::<CSiftAggSpec>()).nord;
        if nord > 0 && st.order.is_null() {
            st.order = sift_pg_base::pg::pg_try_call(|| {
                join_host::ext::sift_agg_order_run(
                    st.gcx.cast(),
                    st.spec.cast(),
                    slot.cast(),
                    ptr::null_mut(),
                    Some(push_group_next),
                    ptr::from_mut(st).cast(),
                )
            })?
            .cast();
        }
        crate::plan::host::pg::clear_tuple(slot)?;
        let per_tup = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?.as_ptr().cast::<PgNode>();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(per_tup.cast());
        let has_row = if !st.order.is_null() {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_order_next(st.order.cast(), slot.cast()))?
        } else if let Some(slot_r) = PgRef::from_raw(slot.cast()) {
            cb_push_group_next(st, slot_r)? != 0
        } else {
            false
        };
        if !has_row {
            return Ok(None);
        }
        crate::plan::host::pg::store_virtual(slot).map(|p| PgRef::from_raw(p))
    }
}
fn push_release(st: &mut PushState) -> Result<(), SiftError> {
    unsafe {
        if !st.order.is_null() {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_order_end(st.order.cast()))?;
            st.order = ptr::null_mut();
        }
        if !st.group.is_null() {
            crate::plan::group::driver::lifecycle::group_free_run(&mut *st.group.cast())?;
            st.group = ptr::null_mut();
        }
        if let Some(cx) = PgRef::from_raw(st.gcx.cast()) {
            mcxt_delete(Some(cx))?;
            st.gcx = ptr::null_mut();
        }
        let sp = &*st.spec.cast::<CSiftAggSpec>();
        if !sp.route.is_null() {
            (*sp.route.cast::<CSiftAggScopeRoute>()).router = ptr::null();
        }
    }
    Ok(())
}
fn push_end(node_r: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    let node: *mut PgNode = node_r.as_ptr().cast();
    let raw = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?[2];
    if raw.is_null() {
        return Ok(());
    }
    let own_slot = unsafe {
        let st = &mut *raw.cast::<PushState>();
        push_release(st)?;
        let cps = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?[1];
        for cp in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(cps.cast()) {
            crate::plan::host::pg::end_node(cp)?;
        }
        if !st.heap.is_null() {
            crate::plan::host::pg::table_close(st.heap, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            st.heap = ptr::null_mut();
        }
        if !st.index.is_null() {
            crate::plan::host::pg::index_close(st.index, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            st.index = ptr::null_mut();
        }
        st.own_slot
    };
    join_host::structs::tail::update_state(planner_node(&node.cast()), None, 2)?[0];
    pg_drop_owned_slot(unsafe { PgRef::from_raw(own_slot) })
}
fn push_rescan(node_r: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    let node: *mut PgNode = node_r.as_ptr().cast();
    unsafe {
        let st_ptr = push_state_ptr(node_r)?;
        let st = &mut *st_ptr.as_ptr();
        push_release(st)?;
        crate::plan::node::misc::exec_reset_res(st.spec.cast::<CSiftAggSpec>().as_ref())?;
        st.ran = false;
        st.nvalues = 0;
        st.stats = FromZeros::new_zeroed();
        crate::plan::host::inlines::sift_cscan_rescan(PgRef::from_raw(node))?;
        Ok(())
    }
}
fn push_explain(node_r: PgRef<'_, sys::Node>, es_r: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    let node: *mut PgNode = node_r.as_ptr().cast();
    let es: *mut PgNode = es_r.as_ptr().cast();
    unsafe {
        let st_ptr = push_state_ptr(node_r)?;
        let st = &*st_ptr.as_ptr();
        let (is_table, relid, route_ptr) = {
            let sp = &*st.spec.cast::<CSiftAggSpec>();
            (sp.is_table, sp.relid, sp.route)
        };
        let src_oid = join_host::structs::tail::relation_info(if is_table {
            PgRef::from_raw(st.heap.cast())
        } else {
            PgRef::from_raw(st.index.cast())
        })?[0];
        sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_explain_index(es.cast(), src_oid as u32, is_table))?;
        explain_text(es_r, c"Join Key Filter", c"Pushed into source scan")?;
        let cps = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?[1];
        let mode = u64::from(if st.semi { SAGG_J_SEMI_EQUI } else { SAGG_J_INNER_EQUI });
        crate::plan::node::explain::explain_join_names(PgListRef::from_raw(cps.cast()), mode as u32, &*es.cast())?;
        if st.ran {
            explain_int(es_r, c"Join Key Values Pushed", i64::from(st.nvalues))?;
            explain_int(es_r, c"Join Key Filters", 1)?;
        }
        sift_pg_base::pg::pg_try_call(|| {
            join_host::ext::sift_agg_explain_groups(st.spec.cast(), st.order.cast(), 0, es.cast())
        })?;
        if let Some(es_ref) = PgRef::from_raw(es.cast()) {
            explain_lookup_reads(PgListRef::from_raw(cps.cast()), es_ref)?;
        }
        if let Some(route) = route_ptr.cast::<CSiftAggScopeRoute>().as_ref() {
            explain_route(route, relid, &*es.cast::<sift_abi::PgExplainState>())?;
        }
        if join_host::explainstate_analyze({ PgRef::from_raw(es.cast()) })? != 0 && st.ran {
            let mut ex: CSiftAggExplainStats = FromZeros::new_zeroed();
            sift_agg_explain_scan_stats(&st.stats, &mut ex);
            join_host::ext::tail::explain_filter(es_r, &ex)?;
        }
        Ok(())
    }
}
pub fn push_cscan_exec<'pg>(
    op: JoinScanStep,
    node: PgRef<'pg, sys::Node>,
    a: Option<PgRef<'pg, sys::Node>>,
    b: Option<PgRef<'pg, sys::Node>>,
    flags: c_int,
) -> Result<ScanOutput<'pg>, SiftError> {
    match op {
        JoinScanStep::Begin => {
            if let Some(estate) = a {
                push_begin(node, estate, flags)?;
            }
            Ok(ScanOutput::Done)
        }
        JoinScanStep::Next => push_next(node).map(ScanOutput::from),
        JoinScanStep::End => {
            push_end(node)?;
            Ok(ScanOutput::Done)
        }
        JoinScanStep::Rescan => {
            push_rescan(node)?;
            Ok(ScanOutput::Done)
        }
        JoinScanStep::Explain => {
            if let Some(es) = b {
                push_explain(node, es)?;
            }
            Ok(ScanOutput::Done)
        }
        _ => Ok(ScanOutput::Done),
    }
}
fn explain_text(es: PgRef<'_, sys::Node>, k: &CStr, v: &CStr) -> Result<(), SiftError> {
    join_host::explain_text(Some(es), k, unsafe { PgRef::from_raw(v.as_ptr().cast()) })
}
fn explain_int(es: PgRef<'_, sys::Node>, k: &CStr, val: i64) -> Result<(), SiftError> {
    join_host::explain_integer(Some(es), k, None, val)
}
