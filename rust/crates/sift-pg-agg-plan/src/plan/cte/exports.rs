use crate::guard;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost, pg_list_from};
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::adaptive_keys::{
    adaptive_branch_rs, probe_once_begin_rs, probe_once_end_rs, probe_once_open_rs, try_adaptive_key_plan_rs,
};
use crate::plan::cte::cols_api::{
    member_vatt_rs, plan_index_rs, plan_json_vars_or_test_rs, plan_read_column_rs, plan_table_rs, resolve_column_rs,
    resolve_datum_col_rs,
};
use crate::plan::cte::engines::run_resolve_rte_values_rows_rs;
use crate::plan::cte::gsets_prune::window_isolates_key_rs;
use crate::plan::cte::hoist::{hit_deferred_fences_rs, wrap_rte_offset_zero_rs};
use crate::plan::cte::lateral::{
    lateral_drop_unused_rs, lateral_inline_laterals_rs, lateral_inline_mappings_rs, lateral_place_dimension_unnests_rs,
    lateral_raising_ok_rs,
};
use crate::plan::cte::leaf::{folded_cache_new, p_list_free};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::read::run_cte_readers_raise_alike_rs;
use crate::plan::cte::scan::{plan_has_repeated_lateral_work_rs, tuplestore_cost_rs};
use crate::plan::cte::tree::{child_cols_read, planner_replaces};
use crate::plan::pb::exports::planner_entry;
use core::ffi::{c_char, c_int};
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::Node;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::hoist_driver::{
    run_collect_deferred_fences, run_hoist_in_body_and_deps, run_join_needs_deferred_fence, run_needs_materialization,
    run_prepare_safe_queries, run_restore_deferred_fences, run_tag_deferred_fences, run_wrap_deferred_fences,
};
use sift_plan_ir::cte::hoist_fences::DeferredFence;
use sift_plan_ir::cte::join_order_driver::run_test_unmapped_cte_scan;
use sift_plan_ir::cte::join_pin_driver::{run_mark_join_origins, run_restore_join_origins, run_tag_join_inputs};
use sift_plan_ir::cte::projection_driver::{run_prepare_filters, run_prune_materialized_outputs};
use sift_plan_ir::cte::props_driver::{SPINE_NONEMPTY, run_func_series_nonempty, run_series_nonempty_ex};
use sift_plan_ir::cte::read_eval_driver::run_float_agg_ok;
use sift_plan_ir::cte::scan_driver::{run_discover_scans, run_reads_scannable_walk};
use sift_plan_ir::cte::scope_driver::run_cte_scope_key;
use sift_plan_ir::gsets_driver::{run_plain_grouping_sets, run_prune_grouping_sets};

#[inline]
pub unsafe extern "C" fn sift_agg_adaptive_branch(r: *mut sift_abi::HostPlannerInfo) -> u32 {
    // SAFETY: caller passes null or a live `PlannerInfo`.
    planner_entry(|| Ok(adaptive_branch_rs(unsafe { PgRef::from_raw(r.cast()) })))
}
pub unsafe extern "C" fn sift_agg_plan_index(p: *mut PgNode, r: *mut PgNode) {
    planner_entry(|| plan_index_rs(p, r))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_json_vars(p: *mut PgNode, e: *mut PgNode, v: bool) -> *mut PgNode {
    planner_entry(|| Ok(plan_json_vars_or_test_rs(p, (e) as usize as u64, v, false)? as *mut _))
}
pub fn sift_agg_plan_read_column(
    p: NodeOpt<'_>,
    e: NodeOpt<'_>,
    n: bool,
    o: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> Result<bool, SiftError> {
    plan_read_column_rs(p.as_ptr(), e.as_ptr(), n, o)
}
pub unsafe extern "C" fn sift_agg_plan_table(p: *mut PgNode, r: u32) -> bool {
    planner_entry(|| plan_table_rs(p, r))
}
pub unsafe extern "C" fn sift_agg_resolve_column(c: *mut PgNode, e: *mut PgNode, n: bool, o: *mut PgNode) -> bool {
    // SAFETY: caller passes a live `CSiftAggCol` out pointer.
    planner_entry(|| {
        resolve_column_rs(unsafe { PgRef::from_raw(c) }, (e) as usize as u64, n, unsafe { &mut *o.cast() })
    })
}
pub unsafe extern "C" fn sift_agg_drop_unused_laterals(q: *mut PgNode) {
    planner_entry(|| lateral_drop_unused_rs((q) as usize as u64))
}
pub fn sift_agg_inline_laterals(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    lateral_inline_laterals_rs(crate::plan::join::pg::u64_pm(q.as_ptr()))
}
pub fn sift_agg_inline_mappings(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    lateral_inline_mappings_rs(crate::plan::join::pg::u64_pm(q.as_ptr()))
}
pub fn sift_agg_lateral_raising_ok(q: NodeOpt<'_>, rti: u32, r: NodeOpt<'_>) -> Result<bool, SiftError> {
    lateral_raising_ok_rs(crate::plan::join::pg::u64_pm(q.as_ptr()), rti, r)
}
pub fn sift_agg_place_dimension_unnests(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    lateral_place_dimension_unnests_rs(crate::plan::join::pg::u64_pm(q.as_ptr()))
}
pub unsafe extern "C" fn sift_agg_plain_grouping_sets(q: *mut PgNode) {
    planner_entry(|| unsafe {
        crate::plan::bridge::query_tree::with_query(PgRef::from_raw(q), |tree, root| {
            run_plain_grouping_sets(tree, root)
        })
    })
}
pub unsafe extern "C" fn sift_agg_prune_grouping_sets(q: *mut PgNode) -> bool {
    planner_entry(|| unsafe {
        crate::plan::bridge::query_tree::with_query(PgRef::from_raw(q), |tree, root| {
            run_prune_grouping_sets(tree, root)
        })
    })
}
pub fn sift_cte_collect_deferred_fences<'pg>(
    r: NodeOpt<'pg>,
    d: NodeOpt<'pg>,
) -> Result<Vec<DeferredFence<NodeOpt<'pg>>>, SiftError> {
    run_collect_deferred_fences(&mut PgCteHost::default(), r, d)
}
pub fn sift_cte_cols_read(
    q: NodeOpt<'_>,
    rti: u32,
    all: bool,
    u: NodeOpt<'_>,
) -> Result<(*mut PgNode, bool), SiftError> {
    child_cols_read(q, rti, all, u, None, false)
}
pub unsafe extern "C" fn sift_cte_float_agg_ok(a: *mut PgNode, q: *mut PgNode, qa: bool) -> bool {
    planner_entry(|| {
        run_float_agg_ok(&mut PgCteHost::default(), unsafe { PgRef::from_raw(a) }, unsafe { PgRef::from_raw(q) }, qa)
    })
}
pub fn sift_cte_fold_consts(n: NodeOpt<'_>) -> Result<(bool, *mut PgNode), SiftError> {
    let (ok, value) = run_fold_consts(&mut PlannerTree::default(), n, 0, 0)?;
    Ok((ok, value.map_or(core::ptr::null_mut(), PgRef::as_ptr)))
}
pub unsafe extern "C" fn sift_cte_folded_cache() -> *mut PgNode {
    planner_entry(|| folded_cache_new().map(NodePtr::node))
}
pub fn func_series_nonempty(series: NodeOpt<'_>) -> Result<bool, SiftError> {
    run_func_series_nonempty(&mut PgCteHost::default(), series)
}
pub fn sift_cte_hoist_in_body_and_deps(
    t: NodeOpt<'_>,
    ow: NodeOpt<'_>,
    tg: NodeOpt<'_>,
    d: NodeOpt<'_>,
    hoisted: &mut c_int,
) -> Result<(), SiftError> {
    run_hoist_in_body_and_deps(&mut PgCteHost::default(), t, ow, tg, d, hoisted)
}
pub unsafe extern "C" fn sift_cte_join_needs_deferred_fence(r: *mut PgNode) -> bool {
    planner_entry(|| run_join_needs_deferred_fence(&mut PgCteHost::default(), unsafe { PgRef::from_raw(r) }))
}
pub unsafe extern "C" fn sift_cte_mark_join_origins(q: *mut PgNode) -> *mut PgNode {
    planner_entry(|| run_mark_join_origins(&mut PgCteHost::default(), unsafe { PgRef::from_raw(q) }).map(NodePtr::node))
}
pub fn sift_cte_needs_materialization(b: NodeOpt<'_>, d: NodeOpt<'_>, sm: bool) -> Result<bool, SiftError> {
    run_needs_materialization(&mut PgCteHost::default(), b, d, sm)
}
pub fn sift_cte_plan_has_repeated_lateral_work(
    stmt: PgRef<'_, sift_pg_sys::pg::PlannedStmt>,
    memo: PgRef<'_, crate::plan::ir::emit::CScanMemo>,
) -> bool {
    planner_entry(|| plan_has_repeated_lateral_work_rs(stmt, memo))
}
pub fn sift_cte_planner_replaces(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    planner_replaces(n.as_ptr())
}
pub(crate) fn prepare_filters_impl(q: NodeOpt<'_>, pr: bool) -> Result<*mut PgNode, SiftError> {
    let filters = run_prepare_filters(&mut PgCteHost::default(), q, pr)?;
    pg_list_from(filters).map(NodePtr::node)
}
pub fn sift_cte_prepare_safe_queries(
    t: NodeOpt<'_>,
    ow: NodeOpt<'_>,
    b: NodeOpt<'_>,
    d: NodeOpt<'_>,
    rb: bool,
    sq: NodeOpt<'_>,
) -> Result<Option<(*mut PgNode, bool)>, SiftError> {
    Ok(run_prepare_safe_queries(&mut PgCteHost::default(), t, ow, b, d, rb, sq)?
        .map(|(queries, rewritten)| (queries.node(), rewritten)))
}
pub unsafe extern "C" fn sift_cte_probe_once_end(ob: bool) {
    planner_entry(|| probe_once_end_rs(ob))
}
pub unsafe extern "C" fn sift_cte_probe_once_open() -> bool {
    planner_entry(|| Ok(probe_once_open_rs()))
}
pub fn sift_cte_prune_materialized_outputs(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    run_prune_materialized_outputs(&mut PgCteHost::default(), q)
}
pub fn sift_cte_quals_ec_safe(q: NodeOpt<'_>, fl: u8) -> Result<bool, SiftError> {
    let (ok, seen) = run_quals_ec_safe_seen_rs(q, fl, None)?;
    p_list_free(crate::pg::node_ptr(seen));
    Ok(ok)
}
pub unsafe extern "C" fn sift_cte_readers_raise_alike(
    t: *mut PgNode,
    ow: *mut PgNode,
    c: *mut PgNode,
    fc: *mut PgNode,
    pr: u32,
    mc: c_int,
    co: *mut PgNode,
    sq: *mut PgNode,
    fw: bool,
    sa: *mut PgNode,
    fj: *mut PgNode,
    mb: *mut PgNode,
    fr: *mut PgNode,
    dr: *mut PgNode,
) -> bool {
    planner_entry(|| {
        let res = run_cte_readers_raise_alike_rs(
            unsafe { PgRef::from_raw(t) },
            unsafe { PgRef::from_raw(ow) },
            unsafe { PgRef::from_raw(c) },
            unsafe { PgRef::from_raw(fc) },
            pr,
            mc,
            unsafe { PgRef::from_raw(sq) },
            fw,
            !fj.is_null(),
            !mb.is_null(),
            !fr.is_null(),
            !dr.is_null(),
        )?;
        unsafe {
            if res.ok {
                sift_pg_base::guard::write_opt(co.cast(), res.copies);
                sift_pg_base::guard::write_opt(sa.cast(), res.serial_append);
                if let Some(full_join) = fj.cast::<bool>().as_mut() {
                    *full_join |= res.full_join_order;
                }
                sift_pg_base::guard::write_opt(fr.cast(), res.fence_rtes as *mut PgList);
                sift_pg_base::guard::write_opt(dr.cast(), res.deferred_fence_rtes as *mut PgList);
            }
            if res.keep_mat {
                sift_pg_base::guard::write_opt(mb.cast(), res.mat_barriers as *mut PgList);
            }
        }
        Ok(res.ok)
    })
}
pub fn sift_cte_resolve_rte_values_rows(
    q: NodeOpt<'_>,
    r: NodeOpt<'_>,
    oq: PgListRef<'_, Node>,
    d: c_int,
) -> Result<Option<*mut PgList>, SiftError> {
    let outer: Vec<u64> = oq.iter().map(|c| c.map_or(0, |n| crate::plan::join::pg::u64_pm(n.as_ptr()))).collect();
    let rows = crate::pg::u64_ptr::<PgList>(run_resolve_rte_values_rows_rs(q, r, &outer, d)?);
    Ok((!rows.is_null()).then_some(rows))
}
pub fn sift_cte_restore_deferred_fences(f: &[DeferredFence<crate::pg::NodeOpt<'_>>]) {
    run_restore_deferred_fences(&mut PgCteHost::default(), f);
}
pub unsafe extern "C" fn sift_cte_restore_join_origins(s: *mut PgNode, o: *mut PgNode) {
    planner_entry(|| {
        run_restore_join_origins(&mut PgCteHost::default(), unsafe { PgRef::from_raw(s) }, unsafe {
            PgRef::from_raw(o)
        })
    })
}
pub fn sift_cte_scope_key(
    c: NodeOpt<'_>,
    ow: NodeOpt<'_>,
    t: NodeOpt<'_>,
    sq: NodeOpt<'_>,
    fc: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    run_cte_scope_key(&mut PgCteHost::default(), c, ow, t, sq, fc)
}
pub fn sift_cte_tag_deferred_fences(f: &[DeferredFence<crate::pg::NodeOpt<'_>>], s: NodeOpt<'_>) {
    run_tag_deferred_fences(&mut PgCteHost::default(), f, s);
}
pub fn sift_cte_tag_join_inputs(q: NodeOpt<'_>, o: NodeOpt<'_>) -> Result<(), SiftError> {
    run_tag_join_inputs(&mut PgCteHost::default(), q, o)
}
pub fn sift_cte_wrap_deferred_fences(
    f: &[DeferredFence<crate::pg::NodeOpt<'_>>],
    w: NodeOpt<'_>,
) -> Result<(), SiftError> {
    run_wrap_deferred_fences(&mut PgCteHost::default(), f, w)
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_5_exports: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    (sift_agg_drop_unused_laterals as *const PgNode).cast(),
    sift_agg_plain_grouping_sets as *const (),
    sift_agg_prune_grouping_sets as *const (),
    sift_cte_mark_join_origins as *const (),
    sift_cte_probe_once_end as *const (),
    sift_cte_probe_once_open as *const (),
    sift_cte_restore_join_origins as *const (),
]);
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_adaptive_plan(
    cx: *mut PgNode,
    parse: *mut PgNode,
    alt: *const PgNode,
    plain: *const PgNode,
    rewritten: *const PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            *out = try_adaptive_key_plan_rs(
                PgRef::from_raw(cx),
                PgRef::from_raw(parse),
                PgRef::from_raw(alt.cast_mut()),
                PgRef::from_raw(plain.cast_mut()),
                PgRef::from_raw(rewritten.cast_mut()),
            )? as *mut _;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_discover_scans(
    node: *mut PgNode,
    memo: *mut PgNode,
    has_cte: *mut bool,
    scannable: *mut bool,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            *found = run_discover_scans(
                &mut PgCteHost::default(),
                borrow_node(node),
                borrow_node(memo),
                &mut *has_cte,
                &mut *scannable,
            )?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_reads_scannable(
    node: *mut PgNode,
    memo: *mut PgNode,
    walk: *mut PgNode,
    scannable: *mut bool,
    producer: *mut bool,
    copies: *mut i32,
    raises: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            (*scannable, *producer, *copies, *raises) = run_reads_scannable_walk(
                &mut PgCteHost::default(),
                borrow_node(node),
                borrow_node(memo),
                borrow_node(walk),
            )?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_test_unmapped(
    plan: *mut PgNode,
    stmt: *mut PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            *out = run_test_unmapped_cte_scan(
                &mut super::join_order::JoinPlans(&super::leaf::JoinOriginsRs::default()),
                PgRef::from_raw(plan),
                PgRef::from_raw(stmt),
            )?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_member_att(
    arg: *mut PgNode,
    expr: *const PgNode,
    att: *mut i32,
    typid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            let (number, ty) = member_vatt_rs((arg) as usize as u64, (expr.cast_mut()) as usize as u64)?;
            *att = number;
            if number != 0 {
                *typid = ty;
            };
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_resolve_datum(
    cx: *mut PgNode,
    expr: *const PgNode,
    numeric: bool,
    column: *mut PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            *out = resolve_datum_col_rs(
                PgRef::from_raw(cx),
                (expr.cast_mut()) as usize as u64,
                numeric,
                &mut *column.cast(),
            )?;
            Ok(())
        })
    }
}
pub fn sift_cte_probe_once_begin() -> bool {
    planner_entry(|| probe_once_begin_rs())
}
pub fn sift_agg_window_isolates_key(q: NodeOpt<'_>, r: u32, k: NodeOpt<'_>) -> Result<bool, SiftError> {
    window_isolates_key_rs(q, r, k)
}
pub fn sift_cte_hit_deferred_fences(s: NodeOpt<'_>, n: c_int) -> Result<*mut PgNode, SiftError> {
    hit_deferred_fences_rs(s, n)
}
pub fn sift_cte_series_nonempty(q: NodeOpt<'_>, oq: NodeOpt<'_>) -> Result<bool, SiftError> {
    run_series_nonempty_ex(&mut PgCteHost::default(), q, oq, SPINE_NONEMPTY, None)
}
pub fn sift_cte_tuplestore_cost(s: NodeOpt<'_>, sn: PgListRef<'_, c_char>) -> Result<f64, SiftError> {
    let Some(stmt) = s else {
        return Ok(0.0);
    };
    tuplestore_cost_rs(stmt, sn)
}
pub fn sift_cte_wrap_rte_offset_zero(r: NodeOpt<'_>) -> Result<(), SiftError> {
    wrap_rte_offset_zero_rs(r)
}
