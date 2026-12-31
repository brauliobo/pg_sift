use crate::guard;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_append};
use crate::plan::bridge::pg_ast::{from_ptr, to_ptr};
use crate::plan::cte::adaptive_keys::{
    adaptive_branch_rs, probe_once_begin_rs, probe_once_end_rs, probe_once_open_rs, try_adaptive_key_plan_rs,
};
use crate::plan::cte::cols_api::{
    member_vatt_rs, plan_index_rs, plan_json_vars_or_test_rs, plan_read_column_rs, plan_table_rs, resolve_column_rs,
    resolve_datum_col_rs,
};
use crate::plan::cte::engines::run_resolve_rte_values_rows_rs;
use crate::plan::cte::fold::folded_query_cached_rs;
use crate::plan::cte::gsets_prune::window_isolates_key_rs;
use crate::plan::cte::hoist::{hit_deferred_fences_rs, wrap_rte_offset_zero_rs};
use crate::plan::cte::lateral::{
    lateral_drop_unused_rs, lateral_inline_laterals_rs, lateral_inline_mappings_rs, lateral_place_dimension_unnests_rs,
    lateral_raising_ok_rs,
};
use crate::plan::cte::leaf::{folded_cache_new, join_origins_new, p_list_free};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::read::run_cte_readers_raise_alike_rs;
use crate::plan::cte::scan::{plan_has_repeated_lateral_work_rs, tuplestore_cost_rs};
use crate::plan::cte::tree::{child_cols_read, planner_replaces};
use crate::plan::pb::exports::planner_entry;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::Node;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::hoist_driver::{
    run_collect_deferred_fences, run_hoist_in_body_and_deps, run_join_needs_deferred_fence, run_needs_materialization,
    run_prepare_safe_queries, run_restore_deferred_fences, run_tag_deferred_fences, run_wrap_deferred_fences,
};
use sift_plan_ir::cte::join_order_driver::{run_join_orders_match, run_test_unmapped_cte_scan};
use sift_plan_ir::cte::join_pin_driver::{run_mark_join_origins, run_restore_join_origins, run_tag_join_inputs};
use sift_plan_ir::cte::projection_driver::{run_prepare_filters, run_prune_materialized_outputs};
use sift_plan_ir::cte::props_driver::{SPINE_NONEMPTY, run_func_series_nonempty, run_series_nonempty_ex};
use sift_plan_ir::cte::read_eval_driver::run_float_agg_ok;
use sift_plan_ir::cte::scan_driver::{run_discover_scans, run_reads_scannable_walk};
use sift_plan_ir::cte::scope_driver::run_cte_scope_key;
use sift_plan_ir::gsets_driver::{run_plain_grouping_sets, run_prune_grouping_sets};
use sift_plan_ir::pg_ast::PgPtr;

#[inline]
fn opt_ptr(r: Option<PgRef<'_, PgNode>>) -> *mut PgNode {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}
#[inline]
fn opt_pg(r: Option<PgRef<'_, PgNode>>) -> PgPtr {
    from_ptr(opt_ptr(r))
}
pub unsafe extern "C" fn sift_agg_adaptive_branch(r: *mut sift_abi::HostPlannerInfo) -> u32 {
    // SAFETY: caller passes null or a live `PlannerInfo`.
    planner_entry(|| Ok(adaptive_branch_rs(unsafe { PgRef::from_raw(r.cast()) })))
}
pub unsafe extern "C" fn sift_agg_plan_index(p: *mut sift_abi::PgNode, r: *mut sift_abi::PgNode) {
    planner_entry(|| plan_index_rs(p, r))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_json_vars(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    v: bool,
) -> *mut sift_abi::PgNode {
    planner_entry(|| Ok(plan_json_vars_or_test_rs(p, (e) as usize as u64, v, false)? as *mut _))
}
pub fn sift_agg_plan_read_column(
    p: Option<PgRef<'_, PgNode>>,
    e: Option<PgRef<'_, PgNode>>,
    n: bool,
    o: &mut sift_pg_agg_abi::core_expr_str::CSiftAggCol,
) -> Result<bool, SiftError> {
    plan_read_column_rs(opt_ptr(p), opt_ptr(e), n, o)
}
pub unsafe extern "C" fn sift_agg_plan_table(p: *mut sift_abi::PgNode, r: u32) -> bool {
    planner_entry(|| plan_table_rs(p, r))
}
pub unsafe extern "C" fn sift_agg_resolve_column(
    c: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    n: bool,
    o: *mut sift_abi::PgNode,
) -> bool {
    // SAFETY: caller passes a live `CSiftAggCol` out pointer.
    planner_entry(|| resolve_column_rs(from_ptr(c), (e) as usize as u64, n, unsafe { &mut *o.cast() }))
}
pub unsafe extern "C" fn sift_agg_drop_unused_laterals(q: *mut sift_abi::PgNode) {
    planner_entry(|| lateral_drop_unused_rs((q) as usize as u64))
}
pub fn sift_agg_inline_laterals(q: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    lateral_inline_laterals_rs(crate::plan::join::pg::u64_pm(opt_ptr(q)))
}
pub fn sift_agg_inline_mappings(q: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    lateral_inline_mappings_rs(crate::plan::join::pg::u64_pm(opt_ptr(q)))
}
pub fn sift_agg_lateral_raising_ok(
    q: Option<PgRef<'_, PgNode>>,
    rti: u32,
    r: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    lateral_raising_ok_rs(crate::plan::join::pg::u64_pm(opt_ptr(q)), rti, r)
}
pub fn sift_agg_place_dimension_unnests(q: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    lateral_place_dimension_unnests_rs(crate::plan::join::pg::u64_pm(opt_ptr(q)))
}
pub unsafe extern "C" fn sift_agg_plain_grouping_sets(q: *mut sift_abi::PgNode) {
    planner_entry(|| run_plain_grouping_sets(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_agg_prune_grouping_sets(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_prune_grouping_sets(&mut PgCteHost, from_ptr(q)))
}
pub fn sift_cte_collect_deferred_fences(
    r: Option<PgRef<'_, PgNode>>,
    d: Option<PgRef<'_, PgNode>>,
) -> Result<*mut PgNode, SiftError> {
    run_collect_deferred_fences(&mut PgCteHost, opt_pg(r), opt_pg(d)).map(to_ptr)
}
pub fn sift_cte_cols_read(
    q: Option<PgRef<'_, PgNode>>,
    rti: u32,
    all: bool,
    u: Option<PgRef<'_, PgNode>>,
) -> Result<(*mut PgNode, bool), SiftError> {
    child_cols_read(opt_ptr(q), rti, all, opt_ptr(u), ptr::null_mut(), false)
}
pub unsafe extern "C" fn sift_cte_float_agg_ok(a: *mut sift_abi::PgNode, q: *mut sift_abi::PgNode, qa: bool) -> bool {
    planner_entry(|| run_float_agg_ok(&mut PgCteHost, from_ptr(a), from_ptr(q), qa))
}
pub fn sift_cte_fold_consts(n: Option<PgRef<'_, PgNode>>) -> Result<(bool, *mut PgNode), SiftError> {
    let (ok, value) = run_fold_consts(&mut PgCteHost, opt_pg(n), 0, 0)?;
    Ok((ok, value.node()))
}
pub unsafe extern "C" fn sift_cte_folded_cache() -> *mut sift_abi::PgNode {
    planner_entry(|| folded_cache_new().map(to_ptr))
}
pub fn sift_cte_folded_query_cached(
    fc: Option<PgRef<'_, PgNode>>,
    q: Option<PgRef<'_, PgNode>>,
) -> Result<*mut PgNode, SiftError> {
    folded_query_cached_rs(opt_pg(fc), opt_pg(q)).map(to_ptr)
}
pub fn func_series_nonempty(series: PgPtr) -> Result<bool, SiftError> {
    run_func_series_nonempty(&mut PgCteHost, series)
}
pub fn sift_cte_hoist_in_body_and_deps(
    t: Option<PgRef<'_, PgNode>>,
    ow: Option<PgRef<'_, PgNode>>,
    tg: Option<PgRef<'_, PgNode>>,
    d: Option<PgRef<'_, PgNode>>,
    hoisted: &mut c_int,
) -> Result<(), SiftError> {
    run_hoist_in_body_and_deps(&mut PgCteHost, opt_pg(t), opt_pg(ow), opt_pg(tg), opt_pg(d), hoisted)
}
pub unsafe extern "C" fn sift_cte_join_needs_deferred_fence(r: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_join_needs_deferred_fence(&mut PgCteHost, from_ptr(r)))
}
pub unsafe extern "C" fn sift_cte_mark_join_origins(q: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    planner_entry(|| run_mark_join_origins(&mut PgCteHost, from_ptr(q)).map(to_ptr))
}
pub fn sift_cte_needs_materialization(
    b: Option<PgRef<'_, PgNode>>,
    d: Option<PgRef<'_, PgNode>>,
    sm: bool,
) -> Result<bool, SiftError> {
    run_needs_materialization(&mut PgCteHost, opt_pg(b), opt_pg(d), sm)
}
pub fn sift_cte_plan_has_repeated_lateral_work(s: *mut sift_abi::PgNode, m: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| plan_has_repeated_lateral_work_rs(from_ptr(s), from_ptr(m)))
}
pub fn sift_cte_planner_replaces(n: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    planner_replaces(opt_ptr(n))
}
pub(crate) fn prepare_filters_impl(q: Option<PgRef<'_, PgNode>>, pr: bool) -> Result<*mut PgNode, SiftError> {
    let filters = run_prepare_filters(&mut PgCteHost, opt_pg(q), pr)?;
    filters.into_iter().try_fold(PgPtr::default(), pg_list_append).map(to_ptr)
}
pub fn sift_cte_prepare_safe_queries(
    t: Option<PgRef<'_, PgNode>>,
    ow: Option<PgRef<'_, PgNode>>,
    b: Option<PgRef<'_, PgNode>>,
    d: Option<PgRef<'_, PgNode>>,
    rb: bool,
    sq: Option<PgRef<'_, PgNode>>,
) -> Result<Option<(*mut PgNode, bool)>, SiftError> {
    Ok(run_prepare_safe_queries(&mut PgCteHost, opt_pg(t), opt_pg(ow), opt_pg(b), opt_pg(d), rb, opt_pg(sq))?
        .map(|(queries, rewritten)| (queries.node(), rewritten)))
}
pub unsafe extern "C" fn sift_cte_probe_once_end(ob: bool) {
    planner_entry(|| probe_once_end_rs(ob))
}
pub unsafe extern "C" fn sift_cte_probe_once_open() -> bool {
    planner_entry(|| Ok(probe_once_open_rs()))
}
pub fn sift_cte_prune_materialized_outputs(q: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    run_prune_materialized_outputs(&mut PgCteHost, opt_pg(q))
}
pub fn sift_cte_quals_ec_safe(q: Option<PgRef<'_, PgNode>>, fl: u8) -> Result<bool, SiftError> {
    let (ok, seen) = run_quals_ec_safe_seen_rs(opt_pg(q), fl, PgPtr::default())?;
    p_list_free(crate::pg::node_ptr(seen));
    Ok(ok)
}
pub unsafe extern "C" fn sift_cte_readers_raise_alike(
    t: *mut sift_abi::PgNode,
    ow: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    fc: *mut sift_abi::PgNode,
    pr: u32,
    mc: c_int,
    co: *mut sift_abi::PgNode,
    sq: *mut sift_abi::PgNode,
    fw: bool,
    sa: *mut sift_abi::PgNode,
    fj: *mut sift_abi::PgNode,
    mb: *mut sift_abi::PgNode,
    fr: *mut sift_abi::PgNode,
    dr: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        let res = run_cte_readers_raise_alike_rs(
            from_ptr(t),
            from_ptr(ow),
            from_ptr(c),
            from_ptr(fc),
            pr,
            mc,
            from_ptr(sq),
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
    q: Option<PgRef<'_, PgNode>>,
    r: Option<PgRef<'_, PgNode>>,
    oq: PgListRef<'_, Node>,
    d: c_int,
) -> Result<Option<*mut PgList>, SiftError> {
    let outer: Vec<u64> = oq.iter().map(|c| c.map_or(0, |n| crate::plan::join::pg::u64_pm(n.as_ptr()))).collect();
    let rows = crate::pg::u64_ptr::<PgList>(run_resolve_rte_values_rows_rs(q, r, &outer, d)?);
    Ok((!rows.is_null()).then_some(rows))
}
pub fn sift_cte_restore_deferred_fences(f: Option<PgRef<'_, PgNode>>) {
    run_restore_deferred_fences(&mut PgCteHost, opt_pg(f));
}
pub unsafe extern "C" fn sift_cte_restore_join_origins(s: *mut sift_abi::PgNode, o: *mut sift_abi::PgNode) {
    planner_entry(|| run_restore_join_origins(&mut PgCteHost, from_ptr(s), from_ptr(o)))
}
pub fn sift_cte_same_join_order(
    p: Option<PgRef<'_, PgNode>>,
    r: Option<PgRef<'_, PgNode>>,
    o: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    run_join_orders_match(&mut PgCteHost, opt_pg(p), opt_pg(r), opt_pg(o), false)
}
pub fn sift_cte_scope_key(
    c: Option<PgRef<'_, PgNode>>,
    ow: Option<PgRef<'_, PgNode>>,
    t: Option<PgRef<'_, PgNode>>,
    sq: Option<PgRef<'_, PgNode>>,
    fc: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    run_cte_scope_key(&mut PgCteHost, opt_pg(c), opt_pg(ow), opt_pg(t), opt_pg(sq), opt_pg(fc))
}
pub fn sift_cte_swapped_join_order(
    p: Option<PgRef<'_, PgNode>>,
    r: Option<PgRef<'_, PgNode>>,
    o: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    run_join_orders_match(&mut PgCteHost, opt_pg(p), opt_pg(r), opt_pg(o), true)
}
pub fn sift_cte_tag_deferred_fences(f: Option<PgRef<'_, PgNode>>, s: Option<PgRef<'_, PgNode>>) {
    run_tag_deferred_fences(&mut PgCteHost, opt_pg(f), opt_pg(s));
}
pub fn sift_cte_tag_join_inputs(q: Option<PgRef<'_, PgNode>>, o: Option<PgRef<'_, PgNode>>) -> Result<(), SiftError> {
    run_tag_join_inputs(&mut PgCteHost, opt_pg(q), opt_pg(o))
}
pub fn sift_cte_wrap_deferred_fences(
    f: Option<PgRef<'_, PgNode>>,
    w: Option<PgRef<'_, PgNode>>,
) -> Result<(), SiftError> {
    run_wrap_deferred_fences(&mut PgCteHost, opt_pg(f), opt_pg(w))
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_5_exports: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    (sift_agg_drop_unused_laterals as *const sift_abi::PgNode).cast(),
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
                from_ptr(cx),
                from_ptr(parse),
                from_ptr(alt.cast_mut()),
                from_ptr(plain.cast_mut()),
                from_ptr(rewritten.cast_mut()),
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
            *found =
                run_discover_scans(&mut PgCteHost, PgPtr::new(node), PgPtr::new(memo), &mut *has_cte, &mut *scannable)?;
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
            (*scannable, *producer, *copies, *raises) =
                run_reads_scannable_walk(&mut PgCteHost, PgPtr::new(node), PgPtr::new(memo), PgPtr::new(walk))?;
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
            *out = run_test_unmapped_cte_scan(&mut PgCteHost, PgPtr::new(plan), PgPtr::new(stmt), join_origins_new()?)?;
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
            *out = resolve_datum_col_rs(from_ptr(cx), (expr.cast_mut()) as usize as u64, numeric, &mut *column.cast())?;
            Ok(())
        })
    }
}
pub fn sift_cte_probe_once_begin() -> bool {
    planner_entry(|| probe_once_begin_rs())
}
pub fn sift_agg_window_isolates_key(
    q: Option<PgRef<'_, PgNode>>,
    r: u32,
    k: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    window_isolates_key_rs(q, r, k)
}
pub fn sift_cte_hit_deferred_fences(s: Option<PgRef<'_, PgNode>>, n: c_int) -> Result<*mut PgNode, SiftError> {
    hit_deferred_fences_rs(s, n)
}
pub fn sift_cte_series_nonempty(
    q: Option<PgRef<'_, PgNode>>,
    oq: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    run_series_nonempty_ex(&mut PgCteHost, opt_pg(q), opt_pg(oq), SPINE_NONEMPTY, PgPtr::default())
}
pub fn sift_cte_tuplestore_cost(s: Option<PgRef<'_, PgNode>>, sn: PgListRef<'_, c_char>) -> Result<f64, SiftError> {
    let Some(stmt) = s else {
        return Ok(0.0);
    };
    tuplestore_cost_rs(stmt, sn)
}
pub fn sift_cte_wrap_rte_offset_zero(r: Option<PgRef<'_, PgNode>>) -> Result<(), SiftError> {
    wrap_rte_offset_zero_rs(r)
}
