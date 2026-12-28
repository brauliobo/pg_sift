use crate::guard;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_append};
use crate::plan::bridge::pg_ast::{from_ptr, to_ptr};
use crate::plan::cte::adaptive_keys::{
    adaptive_branch_rs, probe_once_begin_rs, probe_once_end_rs, probe_once_open_rs,
    probe_once_stats_hook_rs, try_adaptive_key_plan_rs,
};
use crate::plan::cte::cols::plan_unnest_keys_rs;
use crate::plan::cte::cols_api::{
    member_vatt_rs, pg_derived_col_rs, plan_doc_column_rs, plan_index_rs,
    plan_json_vars_or_test_rs, plan_read_column_rs, plan_table_rs, read_of_rs, resolve_column_rs,
    resolve_datum_col_rs,
};
use crate::plan::cte::engines::run_resolve_rte_values_rows_rs;
use crate::plan::cte::fold::folded_query_cached_rs;
use crate::plan::cte::gsets_prune::window_isolates_key_rs;
use crate::plan::cte::hoist::{hit_deferred_fences_rs, wrap_rte_offset_zero_rs};
use crate::plan::cte::lateral::{
    lateral_drop_unused_rs, lateral_inline_laterals_rs, lateral_inline_mappings_rs,
    lateral_place_dimension_unnests_rs, lateral_raising_ok_rs,
};
use crate::plan::cte::leaf::{folded_cache_new, join_origins_new, p_list_free, p_list_vec};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::read::run_cte_readers_raise_alike_rs;
use crate::plan::cte::scan::{plan_has_repeated_lateral_work_rs, tuplestore_cost_rs};
use crate::plan::cte::tree::{child_cols_read, planner_replaces};
use crate::plan::pb::exports::planner_entry;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::hoist_driver::{
    run_collect_deferred_fences, run_hoist_in_body_and_deps, run_join_needs_deferred_fence,
    run_needs_materialization, run_prepare_safe_queries, run_restore_deferred_fences,
    run_tag_deferred_fences, run_wrap_deferred_fences,
};
use sift_plan_ir::cte::join_order_driver::{run_join_orders_match, run_test_unmapped_cte_scan};
use sift_plan_ir::cte::join_pin_driver::{
    run_mark_join_origins, run_restore_join_origins, run_tag_join_inputs,
};
use sift_plan_ir::cte::policy_driver::run_fact_has_competing_index;
use sift_plan_ir::cte::projection_driver::{run_prepare_filters, run_prune_materialized_outputs};
use sift_plan_ir::cte::props_driver::{
    SPINE_NONEMPTY, run_func_series_nonempty, run_series_nonempty_ex,
};
use sift_plan_ir::cte::read_eval_driver::{run_cte_inlined, run_float_agg_ok};
use sift_plan_ir::cte::scan_driver::{
    run_discover_scans, run_move_readers, run_reads_scannable_walk,
};
use sift_plan_ir::cte::scope_driver::{run_cte_quiet_dimension, run_cte_scope_key};
use sift_plan_ir::gsets_driver::{run_plain_grouping_sets, run_prune_grouping_sets};
use sift_plan_ir::pg_ast::PgPtr;
unsafe fn store<T>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write(value) };
    }
}
pub unsafe extern "C" fn sift_agg_adaptive_branch(r: *mut sift_abi::HostPlannerInfo) -> u32 {
    planner_entry(|| Ok(adaptive_branch_rs(r.cast())))
}
pub unsafe fn sift_agg_pg_derived_col(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    k: bool,
    c: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| pg_derived_col_rs(p, e, k, c))
}
pub unsafe fn sift_agg_plan_doc_column(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| plan_doc_column_rs(p, (e) as usize as u64, o))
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
pub unsafe extern "C" fn sift_agg_plan_read_column(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    n: bool,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| plan_read_column_rs(p, e, n, o))
}
pub unsafe extern "C" fn sift_agg_plan_table(p: *mut sift_abi::PgNode, r: u32) -> bool {
    planner_entry(|| plan_table_rs(p, r))
}
pub unsafe fn sift_agg_plan_unnest_keys(p: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| plan_unnest_keys_rs(p))
}
pub unsafe fn sift_agg_read_of(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    n: bool,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| read_of_rs(p, e, n, o))
}
pub unsafe extern "C" fn sift_agg_resolve_column(
    c: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    n: bool,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| resolve_column_rs(c, (e) as usize as u64, n, o))
}
pub unsafe extern "C" fn sift_agg_drop_unused_laterals(q: *mut sift_abi::PgNode) {
    planner_entry(|| lateral_drop_unused_rs((q) as usize as u64))
}
pub unsafe extern "C" fn sift_agg_inline_laterals(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| lateral_inline_laterals_rs((q) as usize as u64))
}
pub unsafe extern "C" fn sift_agg_inline_mappings(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| lateral_inline_mappings_rs((q) as usize as u64))
}
pub unsafe extern "C" fn sift_agg_lateral_raising_ok(
    q: *mut sift_abi::PgNode,
    rti: u32,
    r: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| lateral_raising_ok_rs((q) as usize as u64, rti, r))
}
pub unsafe extern "C" fn sift_agg_place_dimension_unnests(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| lateral_place_dimension_unnests_rs((q) as usize as u64))
}
pub unsafe extern "C" fn sift_agg_plain_grouping_sets(q: *mut sift_abi::PgNode) {
    planner_entry(|| run_plain_grouping_sets(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_agg_prune_grouping_sets(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_prune_grouping_sets(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_agg_window_isolates_key(
    q: *mut sift_abi::PgNode,
    r: u32,
    k: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| window_isolates_key_rs(q, r, k.cast()))
}
pub unsafe extern "C" fn sift_cte_collect_deferred_fences(
    r: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| {
        run_collect_deferred_fences(&mut PgCteHost, from_ptr(r), from_ptr(d)).map(to_ptr)
    })
}
pub unsafe extern "C" fn sift_cte_cols_read(
    q: *mut sift_abi::PgNode,
    rti: u32,
    all: bool,
    u: *mut sift_abi::PgNode,
    ao: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| {
        let (columns, read_all) = child_cols_read(q, rti, all, u, ptr::null_mut(), false)?;
        unsafe {
            store(ao.cast(), read_all);
        }
        Ok(columns.cast::<sift_abi::PgNode>())
    })
}
pub unsafe extern "C" fn sift_cte_fact_has_competing_index(
    s: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| run_fact_has_competing_index(&mut PgCteHost, from_ptr(s), from_ptr(p)))
}
pub unsafe extern "C" fn sift_cte_float_agg_ok(
    a: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
    qa: bool,
) -> bool {
    planner_entry(|| run_float_agg_ok(&mut PgCteHost, from_ptr(a), from_ptr(q), qa))
}
pub unsafe extern "C" fn sift_cte_fold_consts(
    n: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        let (ok, value) = run_fold_consts(&mut PgCteHost, from_ptr(n), 0, 0)?;
        unsafe {
            store(out.cast(), value.raw);
        }
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_cte_folded_cache() -> *mut sift_abi::PgNode {
    planner_entry(|| folded_cache_new().map(to_ptr))
}
pub unsafe extern "C" fn sift_cte_folded_query_cached(
    fc: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| Ok(folded_query_cached_rs(fc.cast(), q.cast())?))
}
pub unsafe extern "C" fn sift_cte_func_series_nonempty(r: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_func_series_nonempty(&mut PgCteHost, from_ptr(r)))
}
pub unsafe extern "C" fn sift_cte_hit_deferred_fences(
    s: *mut sift_abi::PgNode,
    n: c_int,
) -> *mut sift_abi::PgNode {
    planner_entry(|| Ok(hit_deferred_fences_rs(s, n)?))
}
pub unsafe extern "C" fn sift_cte_hoist_in_body_and_deps(
    t: *mut sift_abi::PgNode,
    ow: *mut sift_abi::PgNode,
    tg: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    h: *mut sift_abi::PgNode,
) {
    planner_entry(|| {
        let mut hoisted = unsafe { *h.cast::<c_int>() };
        run_hoist_in_body_and_deps(
            &mut PgCteHost,
            from_ptr(t),
            from_ptr(ow),
            from_ptr(tg),
            from_ptr(d),
            &mut hoisted,
        )?;
        unsafe {
            *h.cast::<c_int>() = hoisted;
        }
        Ok(())
    })
}
pub unsafe extern "C" fn sift_cte_inlined(c: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_cte_inlined(&mut PgCteHost, from_ptr(c)))
}
pub unsafe extern "C" fn sift_cte_join_needs_deferred_fence(r: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_join_needs_deferred_fence(&mut PgCteHost, from_ptr(r)))
}
pub unsafe extern "C" fn sift_cte_mark_join_origins(
    q: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    planner_entry(|| run_mark_join_origins(&mut PgCteHost, from_ptr(q)).map(to_ptr))
}
pub unsafe fn sift_cte_move_readers(q: *mut sift_abi::PgNode) {
    planner_entry(|| run_move_readers(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_cte_needs_materialization(
    b: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    sm: bool,
) -> bool {
    planner_entry(|| run_needs_materialization(&mut PgCteHost, from_ptr(b), from_ptr(d), sm))
}
pub fn sift_cte_plan_has_repeated_lateral_work(
    s: *mut sift_abi::PgNode,
    m: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| plan_has_repeated_lateral_work_rs(s, m))
}
pub unsafe extern "C" fn sift_cte_planner_replaces(
    n: *mut sift_abi::PgNode,
    _cx: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| planner_replaces(n))
}
pub unsafe extern "C" fn sift_cte_prepare_filters(
    q: *mut sift_abi::PgNode,
    pr: bool,
) -> *mut sift_abi::PgNode {
    planner_entry(|| {
        let filters = run_prepare_filters(&mut PgCteHost, from_ptr(q), pr)?;
        filters
            .into_iter()
            .try_fold(PgPtr::default(), pg_list_append)
            .map(to_ptr)
    })
}
pub unsafe extern "C" fn sift_cte_prepare_safe_queries(
    t: *mut sift_abi::PgNode,
    ow: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    rb: bool,
    sq: *mut sift_abi::PgNode,
    es: *mut sift_abi::PgNode,
    fw: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        let Some((queries, rewritten)) = run_prepare_safe_queries(
            &mut PgCteHost,
            from_ptr(t),
            from_ptr(ow),
            from_ptr(b),
            from_ptr(d),
            rb,
            from_ptr(sq),
        )?
        else {
            return Ok(false);
        };
        unsafe {
            store(es.cast(), queries.raw);
            store(fw.cast(), rewritten);
        }
        Ok(true)
    })
}
pub fn sift_cte_probe_once_begin() -> bool {
    planner_entry(|| probe_once_begin_rs())
}
pub unsafe extern "C" fn sift_cte_probe_once_end(ob: bool) {
    planner_entry(|| probe_once_end_rs(ob))
}
pub unsafe extern "C" fn sift_cte_probe_once_open() -> bool {
    planner_entry(|| Ok(probe_once_open_rs()))
}
pub unsafe extern "C" fn sift_cte_prune_materialized_outputs(q: *mut sift_abi::PgNode) -> bool {
    planner_entry(|| run_prune_materialized_outputs(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_cte_quals_ec_safe(q: *mut sift_abi::PgNode, fl: u8) -> bool {
    planner_entry(|| {
        let (ok, seen) = run_quals_ec_safe_seen_rs(q, fl, ptr::null_mut())?;
        p_list_free(seen as usize as *mut sift_abi::PgNode);
        Ok(ok)
    })
}
pub unsafe fn sift_cte_quiet_dimension(
    c: *mut sift_abi::PgNode,
    t: *mut sift_abi::PgNode,
    ow: *mut sift_abi::PgNode,
    sq: *mut sift_abi::PgNode,
    fc: *mut sift_abi::PgNode,
) -> u32 {
    planner_entry(|| {
        run_cte_quiet_dimension(
            &mut PgCteHost,
            from_ptr(c),
            from_ptr(t),
            from_ptr(ow),
            from_ptr(sq),
            from_ptr(fc),
        )
        .map(u32::from)
    })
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
            crate::plan::cte::read::RunCteReadersRaiseAlikeRsArgs {
                top: t.cast::<PgNode>(),
                owner: ow.cast::<PgNode>(),
                cte: c.cast::<PgNode>(),
                folded_cache: fc.cast(),
                proof: pr,
                max_copies: mc,
                safe_queries: sq.cast::<PgNode>(),
                force_where_raises: fw,
                has_fj_out: !fj.is_null(),
                want_mb: !mb.is_null(),
                want_fr: !fr.is_null(),
                want_dr: !dr.is_null(),
            },
        )?;
        unsafe {
            if res.ok {
                store(co.cast(), res.copies);
                store(sa.cast(), res.serial_append);
                if let Some(full_join) = fj.cast::<bool>().as_mut() {
                    *full_join |= res.full_join_order;
                }
                store(fr.cast(), res.fence_rtes as *mut PgList);
                store(dr.cast(), res.deferred_fence_rtes as *mut PgList);
            }
            if res.keep_mat {
                store(mb.cast(), res.mat_barriers as *mut PgList);
            }
        }
        Ok(res.ok)
    })
}
pub unsafe fn sift_cte_resolve_rte_values_rows(
    q: *mut sift_abi::PgNode,
    r: *mut sift_abi::PgNode,
    oq: *mut sift_abi::PgNode,
    d: c_int,
    ro: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        let outer = p_list_vec(oq);
        let rows = run_resolve_rte_values_rows_rs(q, r, &outer, d)? as usize as *mut PgList;
        unsafe {
            store(ro.cast(), rows);
        }
        Ok(!rows.is_null())
    })
}
pub unsafe extern "C" fn sift_cte_restore_deferred_fences(f: *mut sift_abi::PgNode) {
    planner_entry(|| {
        run_restore_deferred_fences(&mut PgCteHost, from_ptr(f));
        Ok(())
    })
}
pub unsafe extern "C" fn sift_cte_restore_join_origins(
    s: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) {
    planner_entry(|| run_restore_join_origins(&mut PgCteHost, from_ptr(s), from_ptr(o)))
}
pub unsafe extern "C" fn sift_cte_same_join_order(
    p: *mut sift_abi::PgNode,
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        run_join_orders_match(&mut PgCteHost, from_ptr(p), from_ptr(r), from_ptr(o), false)
    })
}
pub unsafe extern "C" fn sift_cte_scope_key(
    c: *mut sift_abi::PgNode,
    ow: *mut sift_abi::PgNode,
    t: *mut sift_abi::PgNode,
    sq: *mut sift_abi::PgNode,
    fc: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        run_cte_scope_key(
            &mut PgCteHost,
            from_ptr(c),
            from_ptr(ow),
            from_ptr(t),
            from_ptr(sq),
            from_ptr(fc),
        )
    })
}
pub unsafe extern "C" fn sift_cte_series_nonempty(
    q: *mut sift_abi::PgNode,
    oq: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        run_series_nonempty_ex(
            &mut PgCteHost,
            from_ptr(q),
            from_ptr(oq),
            SPINE_NONEMPTY,
            PgPtr::default(),
        )
    })
}
pub unsafe extern "C" fn sift_cte_swapped_join_order(
    p: *mut sift_abi::PgNode,
    r: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) -> bool {
    planner_entry(|| {
        run_join_orders_match(&mut PgCteHost, from_ptr(p), from_ptr(r), from_ptr(o), true)
    })
}
pub unsafe extern "C" fn sift_cte_tag_deferred_fences(
    f: *mut sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
) {
    planner_entry(|| {
        run_tag_deferred_fences(&mut PgCteHost, from_ptr(f), from_ptr(s));
        Ok(())
    })
}
pub unsafe extern "C" fn sift_cte_tag_join_inputs(
    q: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) {
    planner_entry(|| run_tag_join_inputs(&mut PgCteHost, from_ptr(q), from_ptr(o)))
}
pub unsafe extern "C" fn sift_cte_tuplestore_cost(
    s: *mut sift_abi::PgNode,
    sn: *mut sift_abi::PgNode,
) -> f64 {
    planner_entry(|| tuplestore_cost_rs(s, sn))
}
pub unsafe extern "C" fn sift_cte_wrap_deferred_fences(
    f: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
) {
    planner_entry(|| run_wrap_deferred_fences(&mut PgCteHost, from_ptr(f), from_ptr(w)))
}
pub unsafe extern "C" fn sift_cte_wrap_rte_offset_zero(r: *mut sift_abi::PgNode) {
    planner_entry(|| wrap_rte_offset_zero_rs(r.cast()))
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
                cx.cast(),
                parse.cast(),
                alt.cast_mut().cast(),
                plain.cast_mut().cast(),
                rewritten.cast_mut().cast(),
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
                &mut PgCteHost,
                PgPtr { raw: node },
                PgPtr { raw: memo },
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
                &mut PgCteHost,
                PgPtr { raw: node },
                PgPtr { raw: memo },
                PgPtr { raw: walk },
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
                &mut PgCteHost,
                PgPtr { raw: plan },
                PgPtr { raw: stmt },
                join_origins_new()?,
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
            let (number, ty) =
                member_vatt_rs((arg) as usize as u64, (expr.cast_mut()) as usize as u64)?;
            *att = number;
            if number != 0 {
                *typid = ty;
            };
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_probe_stats(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *mut PgNode,
    att: i16,
    stats: *mut PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guard::run_ffi(err, || {
            *out = probe_once_stats_hook_rs(
                (root) as usize as u64,
                rte.cast(),
                att,
                (stats) as usize as u64,
            )?;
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
                cx.cast(),
                (expr.cast_mut()) as usize as u64,
                numeric,
                column.cast(),
            )?;
            Ok(())
        })
    }
}
