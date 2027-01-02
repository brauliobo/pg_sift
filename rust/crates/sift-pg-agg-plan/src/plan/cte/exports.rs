use crate::guard;
use crate::pg::{NodeOpt, borrow_node};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::adaptive_keys::{
    adaptive_branch_rs, probe_once_begin_rs, probe_once_end_rs, probe_once_open_rs, try_adaptive_key_plan_rs,
};
pub use crate::plan::cte::cols_api::plan_read_column_rs as sift_agg_plan_read_column;
use crate::plan::cte::cols_api::{plan_index_rs, plan_json_vars_or_test_rs, plan_table_rs, resolve_column_rs};
use crate::plan::cte::engines::run_resolve_rte_values_rows_rs;
pub use crate::plan::cte::gsets_prune::window_isolates_key_rs as sift_agg_window_isolates_key;
pub use crate::plan::cte::hoist::{
    hit_deferred_fences_rs as sift_cte_hit_deferred_fences, wrap_rte_offset_zero_rs as sift_cte_wrap_rte_offset_zero,
};
use crate::plan::cte::lateral::lateral_drop_unused_rs;
pub use crate::plan::cte::lateral::{
    lateral_inline_laterals_rs as sift_agg_inline_laterals, lateral_inline_mappings_rs as sift_agg_inline_mappings,
    lateral_place_dimension_unnests_rs as sift_agg_place_dimension_unnests,
    lateral_raising_ok_rs as sift_agg_lateral_raising_ok,
};
use crate::plan::cte::leaf::folded_cache_new;
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::read::run_cte_readers_raise_alike_rs;
use crate::plan::cte::scan::{plan_has_repeated_lateral_work_rs, tuplestore_cost_rs};
use crate::plan::cte::tree::child_cols_read;
pub use crate::plan::cte::tree::planner_replaces as sift_cte_planner_replaces;
use crate::plan::pb::exports::planner_entry;
use core::ffi::{c_char, c_int};
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::Node;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::hoist_driver::{
    run_collect_deferred_fences, run_hoist_in_body_and_deps, run_join_needs_deferred_fence, run_needs_materialization,
    run_restore_deferred_fences, run_tag_deferred_fences, run_wrap_deferred_fences,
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
fn run_cte_out<T>(out: &mut T, err: Option<&mut SiftErrBuf>, f: impl FnOnce() -> Result<T, SiftError>) -> SiftStatus {
    let err_ptr = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    // SAFETY: `err_ptr` is null or a live error buffer provided by the C caller.
    unsafe { guard::run_ffi(err_ptr, || Ok(*out = f()?)) }
}
#[inline]
pub unsafe extern "C" fn sift_agg_adaptive_branch(r: *mut sift_abi::HostPlannerInfo) -> u32 {
    // SAFETY: caller passes null or a live `PlannerInfo`.
    planner_entry(|| Ok(adaptive_branch_rs(unsafe { PgRef::from_raw(r.cast()) })))
}
pub extern "C" fn sift_agg_plan_index(p: &mut crate::plan::abi::rewrite::CAggPlan, r: &sift_abi::HostRel) {
    planner_entry(|| plan_index_rs(p, r))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_json_vars(p: *mut PgNode, e: *mut PgNode, v: bool) -> *mut PgNode {
    planner_entry(|| Ok(plan_json_vars_or_test_rs(unsafe { borrow_node(p) }, (e) as usize as u64, v, false)? as *mut _))
}
pub extern "C" fn sift_agg_plan_table(p: &mut crate::plan::abi::rewrite::CAggPlan, r: u32) -> bool {
    planner_entry(|| plan_table_rs(p, r))
}
pub unsafe extern "C" fn sift_agg_resolve_column(
    c: *mut core::ffi::c_void,
    e: *const sift_pg_sys::pg::Expr,
    n: bool,
    o: *mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> bool {
    // SAFETY: caller passes a live `CSiftAggCol` out pointer.
    planner_entry(|| {
        let (plan, expr, out) = unsafe { (PgRef::from_raw(c.cast()), PgRef::from_raw(e.cast_mut().cast()), &mut *o) };
        resolve_column_rs(plan, expr, n, false, out)
    })
}
pub extern "C" fn sift_agg_drop_unused_laterals(q: NodeOpt<'_>) {
    planner_entry(|| lateral_drop_unused_rs(q))
}
pub extern "C" fn sift_agg_plain_grouping_sets(q: NodeOpt<'_>) {
    planner_entry(|| crate::plan::bridge::query_tree::with_query(q, |tree, root| run_plain_grouping_sets(tree, root)))
}
pub extern "C" fn sift_agg_prune_grouping_sets(q: NodeOpt<'_>) -> bool {
    planner_entry(|| crate::plan::bridge::query_tree::with_query(q, |tree, root| run_prune_grouping_sets(tree, root)))
}
pub fn sift_cte_collect_deferred_fences<'pg>(
    r: NodeOpt<'pg>,
    d: NodeOpt<'pg>,
) -> Result<Vec<DeferredFence<NodeOpt<'pg>>>, SiftError> {
    run_collect_deferred_fences(&mut PgCteHost::default(), r, d)
}
pub fn sift_cte_cols_read<'pg>(
    q: NodeOpt<'pg>,
    rti: u32,
    all: bool,
    u: NodeOpt<'pg>,
) -> Result<(NodeOpt<'pg>, bool), SiftError> {
    child_cols_read(q, rti, all, u, None, false)
}
pub extern "C" fn sift_cte_float_agg_ok(a: NodeOpt<'_>, q: NodeOpt<'_>, qa: bool) -> bool {
    planner_entry(|| run_float_agg_ok(&mut PgCteHost::default(), a, q, qa))
}
pub fn sift_cte_fold_consts(n: NodeOpt<'_>) -> Result<(bool, NodeOpt<'_>), SiftError> {
    run_fold_consts(&mut PlannerTree::default(), n, 0, 0)
}
pub extern "C" fn sift_cte_folded_cache() -> *mut PgNode {
    planner_entry(|| folded_cache_new().map(PgRefOpt::as_ptr))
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
pub fn sift_cte_join_needs_deferred_fence(root: NodeOpt<'_>) -> Result<bool, SiftError> {
    run_join_needs_deferred_fence(&mut PgCteHost::default(), root)
}
pub extern "C" fn sift_cte_mark_join_origins(q: NodeOpt<'_>) -> *mut PgNode {
    planner_entry(|| run_mark_join_origins(&mut PgCteHost::default(), q).map(PgRefOpt::as_ptr))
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
pub(crate) fn prepare_filters_impl(q: NodeOpt<'_>, pr: bool) -> Result<NodeOpt<'_>, SiftError> {
    let filters = run_prepare_filters(&mut PgCteHost::default(), q, pr)?;
    pg_list_from(filters)
}
pub extern "C" fn sift_cte_probe_once_end(ob: bool) {
    planner_entry(|| probe_once_end_rs(ob))
}
pub extern "C" fn sift_cte_probe_once_open() -> bool {
    planner_entry(|| Ok(probe_once_open_rs()))
}
pub fn sift_cte_prune_materialized_outputs(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    run_prune_materialized_outputs(&mut PgCteHost::default(), q)
}
pub fn sift_cte_quals_ec_safe(q: NodeOpt<'_>, fl: u8) -> Result<bool, SiftError> {
    run_quals_ec_safe_seen_rs(q, fl, &mut Vec::new())
}
pub extern "C" fn sift_cte_readers_raise_alike(
    top: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    cte: NodeOpt<'_>,
    cache: NodeOpt<'_>,
    pr: u32,
    mc: c_int,
    co: Option<&mut i32>,
    safe_queries: NodeOpt<'_>,
    fw: bool,
    sa: Option<&mut bool>,
    fj: Option<&mut bool>,
    mb: Option<&mut *mut PgList>,
    fr: Option<&mut *mut PgList>,
    dr: Option<&mut *mut PgList>,
) -> bool {
    planner_entry(|| {
        let res = run_cte_readers_raise_alike_rs(
            top,
            owner,
            cte,
            cache,
            pr,
            mc,
            safe_queries,
            fw,
            fj.is_some(),
            mb.is_some(),
            fr.is_some(),
            dr.is_some(),
        )?;
        if res.ok {
            if let Some(co) = co {
                *co = res.copies;
            }
            if let Some(sa) = sa {
                *sa = res.serial_append;
            }
            if let Some(full_join) = fj {
                *full_join |= res.full_join_order;
            }
            if let Some(fr) = fr {
                *fr = res.fence_rtes.as_ptr().cast::<PgList>();
            }
            if let Some(dr) = dr {
                *dr = res.deferred_fence_rtes.as_ptr().cast::<PgList>();
            }
        }
        if res.keep_mat
            && let Some(mb) = mb
        {
            *mb = res.mat_barriers.as_ptr().cast::<PgList>();
        }
        Ok(res.ok)
    })
}
pub fn sift_cte_resolve_rte_values_rows<'pg>(
    q: NodeOpt<'pg>,
    r: NodeOpt<'pg>,
    oq: PgListRef<'pg, Node>,
    d: c_int,
) -> Result<NodeOpt<'pg>, SiftError> {
    let outer: Vec<NodeOpt<'pg>> = oq.iter().map(crate::pg::opt_abi).collect();
    run_resolve_rte_values_rows_rs(q, r, &outer, d)
}
pub fn sift_cte_restore_deferred_fences(f: &[DeferredFence<crate::pg::NodeOpt<'_>>]) {
    run_restore_deferred_fences(&mut PgCteHost::default(), f);
}
pub extern "C" fn sift_cte_restore_join_origins(s: NodeOpt<'_>, o: NodeOpt<'_>) {
    planner_entry(|| run_restore_join_origins(&mut PgCteHost::default(), s, o))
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
pub extern "C" fn sift_rs_cte_adaptive_plan(
    cx: NodeOpt<'_>,
    parse: NodeOpt<'_>,
    alt: NodeOpt<'_>,
    plain: NodeOpt<'_>,
    rewritten: NodeOpt<'_>,
    out: &mut *mut PgNode,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    run_cte_out(out, err, || Ok(try_adaptive_key_plan_rs(cx, parse, alt, plain, rewritten)? as *mut _))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cte_discover_scans(
    node: NodeOpt<'_>,
    memo: NodeOpt<'_>,
    has_cte: &mut bool,
    scannable: &mut bool,
    found: &mut bool,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    run_cte_out(found, err, || run_discover_scans(&mut PgCteHost::default(), node, memo, has_cte, scannable))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cte_reads_scannable(
    node: NodeOpt<'_>,
    memo: NodeOpt<'_>,
    walk: NodeOpt<'_>,
    scannable: &mut bool,
    producer: &mut bool,
    copies: &mut i32,
    raises: &mut bool,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let mut tup = (false, false, 0, false);
    let st = run_cte_out(&mut tup, err, || run_reads_scannable_walk(&mut PgCteHost::default(), node, memo, walk));
    if st == SiftStatus::Ok {
        (*scannable, *producer, *copies, *raises) = tup;
    }
    st
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cte_test_unmapped(
    plan: NodeOpt<'_>,
    stmt: NodeOpt<'_>,
    out: &mut bool,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    run_cte_out(out, err, || {
        run_test_unmapped_cte_scan(
            &mut super::join_order::JoinPlans(&super::leaf::JoinOriginsRs::default()),
            plan,
            stmt,
        )
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cte_resolve_datum(
    cx: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    numeric: bool,
    column: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
    out: &mut bool,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    run_cte_out(out, err, || resolve_column_rs(cx, expr, numeric, true, column))
}
pub fn sift_cte_probe_once_begin() -> bool {
    planner_entry(|| probe_once_begin_rs())
}
pub fn sift_cte_series_nonempty(q: NodeOpt<'_>, oq: NodeOpt<'_>) -> Result<bool, SiftError> {
    run_series_nonempty_ex(&mut PgCteHost::default(), q, oq, SPINE_NONEMPTY, None)
}
pub fn sift_cte_tuplestore_cost(s: NodeOpt<'_>, sn: PgListRef<'_, c_char>) -> Result<f64, SiftError> {
    s.map_or(Ok(0.0), |stmt| tuplestore_cost_rs(stmt, sn))
}
