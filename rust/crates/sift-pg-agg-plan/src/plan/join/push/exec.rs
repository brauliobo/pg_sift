use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use crate::hooks::sift_agg_explain_scan_stats;
use crate::hooks::{sift_mem_end, sift_mem_init_sub, sift_mem_used};
use crate::plan::abi::scope::CSiftScopeWeights;
use crate::plan::abi::star::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::plan::host::join as join_host;
use crate::plan::join::lookup_found::explain_lookup_reads;
use crate::plan::join::pg::{JoinScanStep, u64_p};
use crate::plan::join::pg::{
    list_append, list_copy, list_first, list_make_ptrs, list_nth, mcxt_delete, mcxt_reset, pg_copy_object,
    pg_drop_owned_slot, pg_own_box, pg_var_info,
};
use crate::plan::join::search::exports::child_resno;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use crate::plan::scope::route_plan::{build_route, explain_route};
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_cost::join_push::{PushKeyCollector, push_scan_chunk_plan};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCol;
use sift_pg_agg_abi::agg::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
pub fn push_plan_path(
    root_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    _rel: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
    best_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    tlist_r: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    _clauses: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    custom_plans_r: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let root: *mut sift_abi::PgNode = root_r.as_ptr().cast();
    let tlist: *mut sift_abi::PgNode = tlist_r.as_ptr().cast();
    let custom_plans: *mut sift_abi::PgNode = custom_plans_r.as_ptr().cast();
    unsafe {
        let (_, bp) = join_host::ext::tail::custom_path(best_r)?;
        let cpriv = bp.custom_private().map_or(ptr::null_mut(), |n| n.as_ptr().cast::<sift_abi::PgNode>());
        let flags = u64::from(bp.flags());
        let spec_pack = list_first(cpriv.cast())?.cast::<sift_abi::PgNode>();
        let scan_tlist = list_nth(cpriv.cast(), 1)?.cast::<sift_abi::PgNode>();
        let having = list_nth(cpriv.cast(), 2)?.cast::<sift_abi::PgNode>();
        let join = list_nth(cpriv.cast(), 3)?.cast::<sift_abi::PgNode>();
        let spec_ptr = crate::ile::host_spec::spec_unpack_impl(spec_pack.cast(), ptr::null_mut())?;
        let dim_var = list_nth(join.cast(), 1)?.cast::<sift_abi::PgNode>();
        let child_plan = list_first(custom_plans.cast())?.cast::<sift_abi::PgNode>();
        let child_tl = u64_p(join_host::structs::tail::plan(child_plan.cast())?.1);
        let resno = child_resno(child_tl, dim_var as usize as u64)?;
        if resno == 0 {
            return Err(SiftError::invariant("sift: the small side of the join does not give its join column"));
        }
        let rw_tl = crate::plan::host::inlines::sift_vn_rewrite_tlist(tlist)?;
        let rw_qual = crate::plan::host::inlines::sift_vn_rewrite_aggs(having.cast())?;
        let dv = pg_var_info(dim_var.cast())?;
        let join_meta = list_make_ptrs(&[
            list_first(join.cast())? as usize as u64,
            join_host::make_integer(resno as i64 as u64)?,
            join_host::make_integer(u64::from(dv.2))?,
        ])?;
        let cs_priv = list_make_ptrs(&[u64_p(spec_pack), u64_p(join_meta), u64_p(list_nth(join.cast(), 2)?)])?;
        let sp = &*spec_ptr;
        let mut custom_exprs = ptr::null_mut();
        crate::plan::rewrites::path_build::spec_collect_params_impl(sp, &mut |v| {
            custom_exprs = crate::plan::bridge::pg::lappend(custom_exprs, u64_p(v.as_ptr()))?;
            Ok(())
        })?;
        let plan = join_host::complex::tail::custom_scan_plan(
            3,
            rw_tl,
            rw_qual,
            flags,
            custom_plans,
            scan_tlist.cast(),
            cs_priv,
            u64_p(custom_exprs),
        )?[0];
        join_host::complex::tail::register_relation_oid(root, u64::from(sp.relid))?;
        if !sp.route.is_null() {
            let summary_oid = (*sp.route.cast::<CSiftAggScopeRoute>()).summary_oid;
            if summary_oid != 0 {
                join_host::complex::tail::register_relation_oid(root, u64::from(summary_oid))?;
            }
        }
        Ok(plan)
    }
}
pub(crate) struct PushState {
    own_slot: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
    key: *mut sift_abi::PgNode,
    resno: i32,
    elemtype: u32,
    scope_key: *mut sift_abi::PgNode,
    ops: *mut sift_abi::PgNode,
    heap: *mut sift_abi::PgNode,
    index: *mut sift_abi::PgNode,
    gcx: *mut sift_abi::PgNode,
    group: *mut sift_abi::PgNode,
    order: *mut sift_abi::PgNode,
    stats: CSiftAggScanStats,
    nvalues: i32,
    ran: bool,
    semi: bool,
}
fn push_state_ptr(node: PgRef<'_, sys::Node>) -> Result<*mut PushState, SiftError> {
    let raw = join_host::structs::tail::update_state(node.as_ptr().cast(), ptr::null_mut(), 0)?[2];
    if raw.is_null() {
        return Err(SiftError::invariant("sift: missing PushState"));
    }
    Ok(raw.cast())
}
fn push_begin(
    node_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    estate_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    eflags: c_int,
) -> Result<(), SiftError> {
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    let estate: *mut sift_abi::PgNode = estate_r.as_ptr().cast();
    unsafe {
        let cs = join_host::structs::tail::plan_state(node)?.1;
        let cs80 = join_host::structs::tail::scan(cs)?;
        let custom_plans = cs80.2;
        let cpriv = cs80.3;
        let e86 = join_host::structs::tail::executor(estate, 0)?;
        let qcx = e86.0.cast();
        let snap = u64_p(e86.1);
        let param_info = e86.2;
        let spec = crate::ile::host_spec::spec_unpack_impl(list_first(cpriv.cast())?.cast(), param_info)?;
        sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_exec_begin(spec.cast(), node.cast()))?;
        let join = list_nth(cpriv.cast(), 1)?.cast::<sift_abi::PgNode>();
        let key = list_first(join.cast())?.cast::<sift_abi::PgNode>();
        let resno = join_host::integer_value(list_nth(join.cast(), 1)?.cast())? as i64 as i32;
        let elemtype = join_host::integer_value(list_nth(join.cast(), 2)?.cast())? as u32;
        let semi = join_host::boolean_value(list_nth(cpriv.cast(), 2)?.cast())? != 0;
        let (relid, is_table, route_keys) = {
            let sp = &*spec;
            let rk = if !sp.route.is_null() { (*sp.route.cast::<CSiftAggScopeRoute>()).keys } else { ptr::null_mut() };
            (sp.relid, sp.is_table, rk)
        };
        let scope_key =
            if !route_keys.is_null() { join_host::init_expr(route_keys.cast(), node)? } else { ptr::null_mut() };
        let ops = join_host::complex::tail::store_ops_require(u64::from(relid), u64::from(is_table))?;
        let index = if is_table {
            ptr::null_mut::<sift_abi::PgNode>()
        } else {
            join_host::open_index(u64::from(relid))?.cast()
        };
        let heap_oid =
            if is_table { u64::from(relid) } else { join_host::structs::tail::relation_info(index.cast())?[2] };
        let heap = join_host::open_table(heap_oid)?;
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
            crate::ile::keys_src::source_enter_impl(
                if is_table { heap.cast() } else { index.cast() },
                is_table,
                crate::pg::u64_ptr(snap),
            )?;
        }
        let mut cps = 0u64;
        for child in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(custom_plans.cast()) {
            let ps = join_host::init_node(child, estate, eflags as i64 as u64)?;
            cps = list_append(cps, u64_p(ps))?;
        }
        join_host::structs::tail::update_state(node, crate::pg::node_ptr(cps), 1)?[0];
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
                index: index.cast(),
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
        join_host::structs::tail::update_state(node, raw.cast(), 2)?[0];
        Ok(())
    }
}
fn small_side(
    node: PgRef<'_, sys::Node>,
    st: &PushState,
    mt: &mut CMemTracker,
    budget: u64,
) -> Result<(Vec<i64>, u64), SiftError> {
    let cps = join_host::structs::tail::update_state(node.as_ptr().cast(), ptr::null_mut(), 0)?[1];
    let child = list_first((cps).cast())?.cast::<sift_abi::PgNode>();
    let mut coll = PushKeyCollector::new(budget);
    join_host::ext::tail::check_interrupts()?;
    loop {
        let s = join_host::complex::tail::exec_proc_node(child.cast())?;
        join_host::ext::tail::count(0)?[0];
        if !s.1.is_null() {
            break;
        }
        let g = join_host::complex::tail::slot_attr(s.0, st.resno as u64)?;
        if g.1 == 0 {
            let k = join_host::ext::int_key(u64::from(st.elemtype), g.0)? as i64;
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
    node_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    st: &mut PushState,
    estate_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    mt: &mut CMemTracker,
    vals: &[i64],
    array: bool,
) -> Result<(), SiftError> {
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    let estate: *mut sift_abi::PgNode = estate_r.as_ptr().cast();
    let fvar = join_host::boolean_argument(st.key)?;
    let fv = pg_var_info(fvar)?;
    let mut weights: CSiftScopeWeights = FromZeros::new_zeroed();
    weights.col = CSiftAggCol { attno: i32::from(fv.1), typid: fv.2, ..FromZeros::new_zeroed() };
    weights.sorted = vals.as_ptr().cast_mut().cast();
    weights.nsorted = vals.len() as u32;
    weights.byval = true;
    let mut spec: CSiftAggSpec = unsafe { *st.spec.cast::<CSiftAggSpec>() };
    if array {
        let q = pg_copy_object(st.key)?;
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
        let arr_ty = join_host::complex::array_type(u64::from(st.elemtype))?;
        let cnode = join_host::make_const(arr_ty, (-1i32) as i64 as u64, u64_p(ids), 0)?[0];
        join_host::update_expression(crate::pg::node_ptr(q), cnode, 1)?[0];
        let iql = crate::pg::node_ptr(list_append(list_copy(spec.indexqual.cast())?, q)?);
        spec.indexqual = iql.cast();
    } else {
        spec.scope_weights = (&raw const weights).cast();
    }
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_mem_assert_within(ptr::from_mut(mt).cast()))?;
    }
    #[cfg(not(feature = "testing"))]
    let _ = mt;
    let ecxt = join_host::structs::tail::plan_state(node)?.3;
    let snap = join_host::structs::tail::executor(estate, 0)?.1;
    if spec.is_table {
        join_host::complex::tail::dimension_cache_insert(
            st.ops,
            (&raw mut spec).cast(),
            st.heap,
            ecxt,
            st.group,
            snap,
            (&raw mut st.stats).cast(),
        )?;
    } else {
        join_host::complex::tail::dimension_cache_publish(
            st.ops,
            (&raw mut spec).cast(),
            node,
            ecxt,
            st.index,
            st.group,
            st.heap,
            snap,
            (&raw mut st.stats).cast(),
        )?;
    }
    Ok(())
}
fn push_run(
    node_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    st: &mut PushState,
    estate_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<(), SiftError> {
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    let estate: *mut sift_abi::PgNode = estate_r.as_ptr().cast();
    unsafe {
        let e86 = join_host::structs::tail::executor(estate, 0)?;
        let qcx = e86.0;
        let snap = e86.1;
        let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast());
        let slot = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?[0];
        let desc = join_host::complex::tail::slot_values(slot, 0)?.2;
        let budgets = join_host::ext::budgets(0)?;
        let budget = budgets[0] / 2;
        let work_budget = budgets[1];
        st.gcx = join_host::create_child_context(qcx, c"sift agg push groups".as_ptr().cast())?;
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
                let ecxt = join_host::structs::tail::plan_state(node)?.3;
                let router = build_route(
                    &*st.ops.cast(),
                    st.index.cast::<sift_abi::HostRel>().as_ref(),
                    summary_oid,
                    ord,
                    sift_pg_base::pg::planner::live(st.scope_key)?,
                    PgRef::from_raw(ecxt.cast()),
                    PgRef::from_raw(snap.cast()),
                    &*st.gcx.cast(),
                )?;
                (*route_ptr).router = router.cast();
                if !router.is_null() {
                    let (kept_p, total_p) =
                        ((&raw mut (*route_ptr).kept).cast::<c_void>(), (&raw mut (*route_ptr).total).cast::<c_void>());
                    join_host::complex::tail::dimension_cache_scope(
                        st.ops,
                        router.cast_mut().cast(),
                        kept_p.cast(),
                        total_p.cast(),
                    )?;
                }
            }
        }
        let keys_cx =
            join_host::create_child_context(qcx, c"sift agg push keys".as_ptr().cast())?.cast::<sift_abi::HostMemCtx>();
        let mut mt = CMemTracker::default();
        sift_mem_init_sub(&raw mut mt, c"agg_lookup".as_ptr(), keys_cx, true, budget as usize);
        let res = (|| -> Result<(), SiftError> {
            let (all_vals, used_keys) = small_side(node_r, st, &mut mt, budget)?;
            let n = all_vals.len() as i32;
            let mt_used = sift_mem_used(&raw mut mt) as u64;
            let (use_array, chunk) = push_scan_chunk_plan(n, budget, mt_used.max(used_keys), work_budget, is_unnest);
            st.nvalues = n;
            st.group = crate::plan::group::driver::lifecycle::group_new_run(
                st.spec.cast(),
                st.gcx.cast(),
                desc,
                budget,
                false,
            )?
            .cast();
            let chunk_cx = join_host::create_child_context(mt.root_cx.cast(), c"sift agg push chunk".as_ptr().cast())?;
            if !use_array {
                let _mcxt_ch = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast());
                push_scan(node_r, st, estate_r, &mut mt, &all_vals, false)?;
            } else {
                for chunk_vals in all_vals.chunks(chunk.max(1) as usize) {
                    join_host::ext::tail::count(0)?[0];
                    mcxt_reset(sift_pg_base::pg::borrow::PgRef::from_raw(chunk_cx.cast()))?;
                    let _mcxt_ch = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast());
                    push_scan(node_r, st, estate_r, &mut mt, chunk_vals, true)?;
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
    let s3 = join_host::complex::tail::slot_values(slot.as_ptr().cast(), 0)?;
    Ok(u64::from(unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            join_host::ext::sift_agg_group_next(st.group.cast(), s3.0.cast(), s3.1.cast())
        })?
    }))
}
fn push_next(node_r: PgRef<'_, sys::Node>) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    unsafe {
        let st_ptr = push_state_ptr(node_r)?;
        let st = &mut *st_ptr;
        let slot = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?[0];
        let ps82 = join_host::structs::tail::plan_state(node)?;
        let estate = ps82.2;
        let ecxt = u64_p(ps82.3);
        if !st.ran {
            if let Some(estate_r) = PgRef::from_raw(estate.cast()) {
                push_run(node_r, st, estate_r)?;
            }
        }
        let nord = (*st.spec.cast::<CSiftAggSpec>()).nord;
        if nord > 0 && st.order.is_null() {
            st.order = crate::plan::host::invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr(
                join_host::ext::sift_agg_order_run as *mut sift_abi::PgNode,
                st.gcx,
                st.spec,
                slot,
                ptr::null_mut(),
                join_host::join_cb(6)?,
                ptr::from_mut(st).cast(),
            )?;
        }
        join_host::clear_slot(slot)?;
        let per_tup = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(per_tup.cast());
        let has_row = if !st.order.is_null() {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_order_next(st.order.cast(), slot.cast()))?
        } else if let Some(slot_r) = PgRef::from_raw(slot.cast()) {
            cb_push_group_next(st, slot_r)? != 0
        } else {
            false
        };
        if !has_row {
            return Ok(ptr::null_mut());
        }
        join_host::store_virtual(slot).map(|v| v[0])
    }
}
fn push_release(st: &mut PushState) -> Result<(), SiftError> {
    unsafe {
        if !st.order.is_null() {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_order_end(st.order.cast()))?;
            st.order = ptr::null_mut();
        }
        if !st.group.is_null() {
            crate::plan::group::driver::lifecycle::group_free_run(st.group.cast())?;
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
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    let raw = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?[2];
    if raw.is_null() {
        return Ok(());
    }
    let own_slot = unsafe {
        let st = &mut *raw.cast::<PushState>();
        push_release(st)?;
        let cps = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?[1];
        for cp in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(cps.cast()) {
            join_host::end_node(cp)?;
        }
        if !st.heap.is_null() {
            join_host::close_table(st.heap, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            st.heap = ptr::null_mut();
        }
        if !st.index.is_null() {
            join_host::close_index(st.index, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            st.index = ptr::null_mut();
        }
        st.own_slot
    };
    join_host::structs::tail::update_state(node, ptr::null_mut(), 2)?[0];
    pg_drop_owned_slot(own_slot.cast())
}
fn push_rescan(node_r: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    unsafe {
        let st_ptr = push_state_ptr(node_r)?;
        let st = &mut *st_ptr;
        push_release(st)?;
        crate::plan::node::misc::exec_reset_res(st.spec.cast::<CSiftAggSpec>().as_ref())?;
        st.ran = false;
        st.nvalues = 0;
        st.stats = FromZeros::new_zeroed();
        crate::plan::host::inlines::sift_cscan_rescan(node)?;
        Ok(())
    }
}
fn push_explain(node_r: PgRef<'_, sys::Node>, es_r: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    let node: *mut sift_abi::PgNode = node_r.as_ptr().cast();
    let es: *mut sift_abi::PgNode = es_r.as_ptr().cast();
    unsafe {
        let st_ptr = push_state_ptr(node_r)?;
        let st = &*st_ptr;
        let (is_table, relid, route_ptr) = {
            let sp = &*st.spec.cast::<CSiftAggSpec>();
            (sp.is_table, sp.relid, sp.route)
        };
        let src_oid = join_host::structs::tail::relation_info(if is_table { st.heap } else { st.index })?[0];
        sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_explain_index(es.cast(), src_oid as u32, is_table))?;
        explain_text(es_r, c"Join Key Filter", c"Pushed into source scan")?;
        let cps = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?[1];
        let mode = u64::from(if st.semi { SAGG_J_SEMI_EQUI } else { SAGG_J_INNER_EQUI });
        crate::plan::node::explain::explain_join_names(
            sift_pg_base::pg::borrow::PgListRef::from_raw(cps.cast()),
            mode as u32,
            &*es.cast(),
        )?;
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
        if join_host::explainstate_analyze(es)? != 0 && st.ran {
            let mut ex: CSiftAggExplainStats = FromZeros::new_zeroed();
            sift_agg_explain_scan_stats(&raw const st.stats, &raw mut ex);
            join_host::ext::tail::explain_filter(es_r, &ex)?;
        }
        Ok(())
    }
}
pub fn push_cscan_exec(
    op: JoinScanStep,
    node: PgRef<'_, sys::Node>,
    a: Option<PgRef<'_, sys::Node>>,
    b: Option<PgRef<'_, sys::Node>>,
    flags: c_int,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    match op {
        JoinScanStep::Begin => {
            if let Some(estate) = a {
                push_begin(node, estate, flags)?;
            }
            Ok(ptr::null_mut())
        }
        JoinScanStep::Next => push_next(node),
        JoinScanStep::End => {
            push_end(node)?;
            Ok(ptr::null_mut())
        }
        JoinScanStep::Rescan => {
            push_rescan(node)?;
            Ok(ptr::null_mut())
        }
        JoinScanStep::Explain => {
            if let Some(es) = b {
                push_explain(node, es)?;
            }
            Ok(ptr::null_mut())
        }
        _ => Ok(ptr::null_mut()),
    }
}
fn explain_text(es: PgRef<'_, sys::Node>, k: &CStr, v: &CStr) -> Result<(), SiftError> {
    join_host::explain(es.as_ptr().cast(), k.as_ptr().cast(), 0, &[u64_p(v.as_ptr())])?[0];
    Ok(())
}
fn explain_int(es: PgRef<'_, sys::Node>, k: &CStr, val: i64) -> Result<(), SiftError> {
    join_host::explain(es.as_ptr().cast(), k.as_ptr().cast(), 2, &[0, val as u64])?[0];
    Ok(())
}
