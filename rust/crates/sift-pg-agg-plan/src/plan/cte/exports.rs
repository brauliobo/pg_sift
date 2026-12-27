use crate::pg::p2u;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_append};
use crate::plan::bridge::pg_ast::{from_ptr, to_ptr};
use crate::plan::cte::adaptive_keys::{
    adaptive_branch_rs, probe_once_begin_rs, probe_once_end_rs, probe_once_open_rs,
    probe_once_stats_hook_rs, try_adaptive_key_plan_rs,
};
use crate::plan::cte::cols::plan_unnest_keys_rs;
use crate::plan::cte::cols_api::{
    derived_col_rs, doc_nulls_as_presence_rs, gen_raises_rs, member_vatt_rs, pg_derived_col_rs,
    piped_keeps_fact_rs, plan_column_rs, plan_doc_column_rs, plan_expr_column_rs, plan_index_rs,
    plan_json_vars_or_test_rs, plan_opfamily_rs, plan_read_column_rs, plan_rows_notnull_rs,
    plan_table_rs, read_numeric_path_rs, read_of_rs, resolve_column_rs, resolve_datum_col_rs,
    single_refused_rs,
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
use core::ffi::{c_int, c_void};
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
use sift_plan_ir::cte::policy_driver::{
    run_fact_has_competing_index, run_keep_shared_non_scope_dim,
};
use sift_plan_ir::cte::projection_driver::{run_prepare_filters, run_prune_materialized_outputs};
use sift_plan_ir::cte::props_driver::{
    SPINE_NONEMPTY, run_func_series_nonempty, run_series_nonempty_ex,
};
use sift_plan_ir::cte::read_eval_driver::{run_cte_inlined, run_cte_union_all, run_float_agg_ok};
use sift_plan_ir::cte::scan_driver::{
    run_discover_scans, run_lateral_share_eligible, run_move_readers, run_reads_scannable_walk,
};
use sift_plan_ir::cte::scope_driver::{
    run_cte_dimension_candidate, run_cte_quiet_dimension, run_cte_scope_key,
};
use sift_plan_ir::gsets_driver::{run_plain_grouping_sets, run_prune_grouping_sets};
use sift_plan_ir::pg_ast::PgPtr;
unsafe fn store<T>(out: *mut T, value: T) {
    if !out.is_null() {
        unsafe { out.write(value) };
    }
}
pub unsafe fn sift_agg_adaptive_branch(r: *mut c_void) -> u32 {
    planner_entry(|| Ok(adaptive_branch_rs(p2u(r))))
}
pub unsafe extern "C" fn sift_agg_pg_derived_col(
    p: *mut c_void,
    e: *mut c_void,
    k: bool,
    c: *mut c_void,
) -> bool {
    planner_entry(|| pg_derived_col_rs(p2u(p), p2u(e), k, p2u(c)))
}
pub unsafe extern "C" fn sift_agg_plan_doc_column(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> bool {
    planner_entry(|| plan_doc_column_rs(p2u(p), p2u(e), p2u(o)))
}
pub unsafe extern "C" fn sift_agg_plan_index(p: *mut c_void, r: *mut c_void) {
    planner_entry(|| plan_index_rs(p2u(p), p2u(r)))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_plan_json_vars(
    p: *mut c_void,
    e: *mut c_void,
    v: bool,
) -> *mut c_void {
    planner_entry(|| Ok(plan_json_vars_or_test_rs(p2u(p), p2u(e), v, false)? as *mut _))
}
pub unsafe extern "C" fn sift_agg_plan_read_column(
    p: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    planner_entry(|| plan_read_column_rs(p2u(p), p2u(e), n, p2u(o)))
}
pub unsafe extern "C" fn sift_agg_plan_table(p: *mut c_void, r: u32) -> bool {
    planner_entry(|| plan_table_rs(p2u(p), r))
}
pub unsafe extern "C" fn sift_agg_plan_unnest_keys(p: *mut c_void) -> bool {
    planner_entry(|| plan_unnest_keys_rs(p2u(p)))
}
pub unsafe extern "C" fn sift_agg_read_of(
    p: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    planner_entry(|| read_of_rs(p2u(p), p2u(e), n, p2u(o)))
}
pub unsafe extern "C" fn sift_agg_resolve_column(
    c: *mut c_void,
    e: *mut c_void,
    n: bool,
    o: *mut c_void,
) -> bool {
    planner_entry(|| resolve_column_rs(p2u(c), p2u(e), n, p2u(o)))
}
pub unsafe extern "C" fn sift_agg_drop_unused_laterals(q: *mut c_void) {
    planner_entry(|| lateral_drop_unused_rs(p2u(q)))
}
pub unsafe extern "C" fn sift_agg_inline_laterals(q: *mut c_void) -> bool {
    planner_entry(|| lateral_inline_laterals_rs(p2u(q)))
}
pub unsafe extern "C" fn sift_agg_inline_mappings(q: *mut c_void) -> bool {
    planner_entry(|| lateral_inline_mappings_rs(p2u(q)))
}
pub unsafe extern "C" fn sift_agg_lateral_raising_ok(
    q: *mut c_void,
    rti: u32,
    r: *mut c_void,
) -> bool {
    planner_entry(|| lateral_raising_ok_rs(p2u(q), rti, p2u(r)))
}
pub unsafe extern "C" fn sift_agg_place_dimension_unnests(q: *mut c_void) -> bool {
    planner_entry(|| lateral_place_dimension_unnests_rs(p2u(q)))
}
pub unsafe extern "C" fn sift_agg_plain_grouping_sets(q: *mut c_void) {
    planner_entry(|| run_plain_grouping_sets(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_agg_prune_grouping_sets(q: *mut c_void) -> bool {
    planner_entry(|| run_prune_grouping_sets(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_agg_window_isolates_key(
    q: *mut c_void,
    r: u32,
    k: *mut c_void,
) -> bool {
    planner_entry(|| window_isolates_key_rs(p2u(q), r, p2u(k)))
}
pub unsafe extern "C" fn sift_cte_collect_deferred_fences(
    r: *mut c_void,
    d: *mut c_void,
) -> *mut c_void {
    planner_entry(|| {
        run_collect_deferred_fences(&mut PgCteHost, from_ptr(r), from_ptr(d)).map(to_ptr)
    })
}
pub unsafe extern "C" fn sift_cte_cols_read(
    q: *mut c_void,
    rti: u32,
    all: bool,
    u: *mut c_void,
    ao: *mut c_void,
) -> *mut c_void {
    planner_entry(|| {
        let (columns, read_all) = child_cols_read(p2u(q), rti, all, p2u(u), 0, false)?;
        unsafe {
            store(ao.cast(), read_all);
        }
        Ok(columns as *mut _)
    })
}
pub unsafe extern "C" fn sift_cte_dimension_candidate(c: *mut c_void, t: *mut c_void) -> u32 {
    planner_entry(|| {
        run_cte_dimension_candidate(&mut PgCteHost, from_ptr(c), from_ptr(t)).map(u32::from)
    })
}
pub unsafe extern "C" fn sift_cte_fact_has_competing_index(s: *mut c_void, p: *mut c_void) -> bool {
    planner_entry(|| run_fact_has_competing_index(&mut PgCteHost, from_ptr(s), from_ptr(p)))
}
pub unsafe extern "C" fn sift_cte_float_agg_ok(a: *mut c_void, q: *mut c_void, qa: bool) -> bool {
    planner_entry(|| run_float_agg_ok(&mut PgCteHost, from_ptr(a), from_ptr(q), qa))
}
pub unsafe extern "C" fn sift_cte_fold_consts(n: *mut c_void, out: *mut c_void) -> bool {
    planner_entry(|| {
        let (ok, value) = run_fold_consts(&mut PgCteHost, from_ptr(n), 0, 0)?;
        unsafe {
            store(out.cast(), value.raw);
        }
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_cte_folded_cache() -> *mut c_void {
    planner_entry(|| folded_cache_new().map(to_ptr))
}
pub unsafe extern "C" fn sift_cte_folded_query_cached(
    fc: *mut c_void,
    q: *mut c_void,
) -> *mut c_void {
    planner_entry(|| Ok(folded_query_cached_rs(p2u(fc), p2u(q))? as *mut _))
}
pub unsafe extern "C" fn sift_cte_func_series_nonempty(r: *mut c_void) -> bool {
    planner_entry(|| run_func_series_nonempty(&mut PgCteHost, from_ptr(r)))
}
pub unsafe extern "C" fn sift_cte_hit_deferred_fences(s: *mut c_void, n: c_int) -> *mut c_void {
    planner_entry(|| Ok(hit_deferred_fences_rs(p2u(s), n)? as *mut _))
}
pub unsafe extern "C" fn sift_cte_hoist_in_body_and_deps(
    t: *mut c_void,
    ow: *mut c_void,
    tg: *mut c_void,
    d: *mut c_void,
    h: *mut c_void,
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
pub unsafe extern "C" fn sift_cte_inlined(c: *mut c_void) -> bool {
    planner_entry(|| run_cte_inlined(&mut PgCteHost, from_ptr(c)))
}
pub unsafe extern "C" fn sift_cte_join_needs_deferred_fence(r: *mut c_void) -> bool {
    planner_entry(|| run_join_needs_deferred_fence(&mut PgCteHost, from_ptr(r)))
}
pub unsafe extern "C" fn sift_cte_mark_join_origins(q: *mut c_void) -> *mut c_void {
    planner_entry(|| run_mark_join_origins(&mut PgCteHost, from_ptr(q)).map(to_ptr))
}
pub unsafe extern "C" fn sift_cte_move_readers(q: *mut c_void) {
    planner_entry(|| run_move_readers(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_cte_needs_materialization(
    b: *mut c_void,
    d: *mut c_void,
    sm: bool,
) -> bool {
    planner_entry(|| run_needs_materialization(&mut PgCteHost, from_ptr(b), from_ptr(d), sm))
}
pub fn sift_cte_plan_has_repeated_lateral_work(s: *mut c_void, m: *mut c_void) -> bool {
    planner_entry(|| plan_has_repeated_lateral_work_rs(p2u(s), p2u(m)))
}
pub unsafe extern "C" fn sift_cte_planner_replaces(n: *mut c_void, _cx: *mut c_void) -> bool {
    planner_entry(|| planner_replaces(p2u(n)))
}
pub unsafe extern "C" fn sift_cte_prepare_filters(q: *mut c_void, pr: bool) -> *mut c_void {
    planner_entry(|| {
        let filters = run_prepare_filters(&mut PgCteHost, from_ptr(q), pr)?;
        filters
            .into_iter()
            .try_fold(PgPtr::default(), pg_list_append)
            .map(to_ptr)
    })
}
pub unsafe extern "C" fn sift_cte_prepare_safe_queries(
    t: *mut c_void,
    ow: *mut c_void,
    b: *mut c_void,
    d: *mut c_void,
    rb: bool,
    sq: *mut c_void,
    es: *mut c_void,
    fw: *mut c_void,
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
pub unsafe extern "C" fn sift_cte_prune_materialized_outputs(q: *mut c_void) -> bool {
    planner_entry(|| run_prune_materialized_outputs(&mut PgCteHost, from_ptr(q)))
}
pub unsafe extern "C" fn sift_cte_quals_ec_safe(q: *mut c_void, fl: u8) -> bool {
    planner_entry(|| {
        let (ok, seen) = run_quals_ec_safe_seen_rs(p2u(q), fl, 0)?;
        p_list_free(seen);
        Ok(ok)
    })
}
pub unsafe extern "C" fn sift_cte_quiet_dimension(
    c: *mut c_void,
    t: *mut c_void,
    ow: *mut c_void,
    sq: *mut c_void,
    fc: *mut c_void,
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
    t: *mut c_void,
    ow: *mut c_void,
    c: *mut c_void,
    fc: *mut c_void,
    pr: u32,
    mc: c_int,
    co: *mut c_void,
    sq: *mut c_void,
    fw: bool,
    sa: *mut c_void,
    fj: *mut c_void,
    mb: *mut c_void,
    fr: *mut c_void,
    dr: *mut c_void,
) -> bool {
    planner_entry(|| {
        let res = run_cte_readers_raise_alike_rs(
            p2u(t),
            p2u(ow),
            p2u(c),
            p2u(fc),
            pr,
            mc,
            p2u(sq),
            fw,
            !fj.is_null(),
            !mb.is_null(),
            !fr.is_null(),
            !dr.is_null(),
        )?;
        unsafe {
            if res.ok {
                store(co.cast(), res.copies);
                store(sa.cast(), res.serial_append);
                if let Some(full_join) = fj.cast::<bool>().as_mut() {
                    *full_join |= res.full_join_order;
                }
                store(fr.cast(), res.fence_rtes as *mut sift_abi::PgList);
                store(dr.cast(), res.deferred_fence_rtes as *mut sift_abi::PgList);
            }
            if res.keep_mat {
                store(mb.cast(), res.mat_barriers as *mut sift_abi::PgList);
            }
        }
        Ok(res.ok)
    })
}
pub unsafe extern "C" fn sift_cte_resolve_rte_values_rows(
    q: *mut c_void,
    r: *mut c_void,
    oq: *mut c_void,
    d: c_int,
    ro: *mut c_void,
) -> bool {
    planner_entry(|| {
        let outer = p_list_vec(p2u(oq));
        let rows = run_resolve_rte_values_rows_rs(p2u(q), p2u(r), &outer, d)?;
        unsafe {
            store(ro.cast(), rows as *mut sift_abi::PgList);
        }
        Ok(rows != 0)
    })
}
pub unsafe extern "C" fn sift_cte_restore_deferred_fences(f: *mut c_void) {
    planner_entry(|| {
        run_restore_deferred_fences(&mut PgCteHost, from_ptr(f));
        Ok(())
    })
}
pub unsafe extern "C" fn sift_cte_restore_join_origins(s: *mut c_void, o: *mut c_void) {
    planner_entry(|| run_restore_join_origins(&mut PgCteHost, from_ptr(s), from_ptr(o)))
}
pub unsafe extern "C" fn sift_cte_same_join_order(
    p: *mut c_void,
    r: *mut c_void,
    o: *mut c_void,
) -> bool {
    planner_entry(|| {
        run_join_orders_match(&mut PgCteHost, from_ptr(p), from_ptr(r), from_ptr(o), false)
    })
}
pub unsafe extern "C" fn sift_cte_scope_key(
    c: *mut c_void,
    ow: *mut c_void,
    t: *mut c_void,
    sq: *mut c_void,
    fc: *mut c_void,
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
pub unsafe extern "C" fn sift_cte_series_nonempty(q: *mut c_void, oq: *mut c_void) -> bool {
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
    p: *mut c_void,
    r: *mut c_void,
    o: *mut c_void,
) -> bool {
    planner_entry(|| {
        run_join_orders_match(&mut PgCteHost, from_ptr(p), from_ptr(r), from_ptr(o), true)
    })
}
pub unsafe extern "C" fn sift_cte_tag_deferred_fences(f: *mut c_void, s: *mut c_void) {
    planner_entry(|| {
        run_tag_deferred_fences(&mut PgCteHost, from_ptr(f), from_ptr(s));
        Ok(())
    })
}
pub unsafe extern "C" fn sift_cte_tag_join_inputs(q: *mut c_void, o: *mut c_void) {
    planner_entry(|| run_tag_join_inputs(&mut PgCteHost, from_ptr(q), from_ptr(o)))
}
pub unsafe extern "C" fn sift_cte_tuplestore_cost(s: *mut c_void, sn: *mut c_void) -> f64 {
    planner_entry(|| tuplestore_cost_rs(p2u(s), p2u(sn)))
}
pub unsafe extern "C" fn sift_cte_union_all(n: *mut c_void) -> bool {
    planner_entry(|| run_cte_union_all(&mut PgCteHost, from_ptr(n)))
}
pub unsafe extern "C" fn sift_cte_wrap_deferred_fences(f: *mut c_void, w: *mut c_void) {
    planner_entry(|| run_wrap_deferred_fences(&mut PgCteHost, from_ptr(f), from_ptr(w)))
}
pub unsafe extern "C" fn sift_cte_wrap_rte_offset_zero(r: *mut c_void) {
    planner_entry(|| wrap_rte_offset_zero_rs(p2u(r)))
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_5_exports: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    sift_agg_drop_unused_laterals as *const core::ffi::c_void,
    sift_agg_plain_grouping_sets as *const core::ffi::c_void,
    sift_agg_prune_grouping_sets as *const core::ffi::c_void,
    sift_cte_mark_join_origins as *const core::ffi::c_void,
    sift_cte_probe_once_end as *const core::ffi::c_void,
    sift_cte_probe_once_open as *const core::ffi::c_void,
    sift_cte_restore_join_origins as *const core::ffi::c_void,
]);
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_adaptive_plan(
    cx: *mut sift_abi::PgNode,
    parse: *mut sift_abi::PgNode,
    alt: *const sift_abi::PgNode,
    plain: *const sift_abi::PgNode,
    rewritten: *const sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = try_adaptive_key_plan_rs(
                p2u(cx),
                p2u(parse),
                p2u(alt),
                p2u(plain),
                p2u(rewritten),
            )? as *mut _;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_discover_scans(
    node: *mut sift_abi::PgNode,
    memo: *mut sift_abi::PgNode,
    has_cte: *mut bool,
    scannable: *mut bool,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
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
pub unsafe extern "C" fn sift_rs_cte_keep_shared(
    cte: *const sift_abi::PgNode,
    top: *const sift_abi::PgNode,
    scope_only: bool,
    raises: bool,
    below: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = run_keep_shared_non_scope_dim(
                &mut PgCteHost,
                PgPtr {
                    raw: cte.cast_mut(),
                },
                PgPtr {
                    raw: top.cast_mut(),
                },
                scope_only,
                raises,
                below,
            )?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_lateral_share(
    cte: *const sift_abi::PgNode,
    owner: *const sift_abi::PgNode,
    top: *const sift_abi::PgNode,
    raises: bool,
    below: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = run_lateral_share_eligible(
                &mut PgCteHost,
                PgPtr {
                    raw: cte.cast_mut(),
                },
                PgPtr {
                    raw: owner.cast_mut(),
                },
                PgPtr {
                    raw: top.cast_mut(),
                },
                raises,
                below,
            )?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_reads_scannable(
    node: *mut sift_abi::PgNode,
    memo: *mut sift_abi::PgNode,
    walk: *mut sift_abi::PgNode,
    scannable: *mut bool,
    producer: *mut bool,
    copies: *mut i32,
    raises: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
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
    plan: *mut sift_abi::PgNode,
    stmt: *mut sift_abi::PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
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
    arg: *mut sift_abi::PgNode,
    expr: *const sift_abi::PgNode,
    att: *mut i32,
    typid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let (number, ty) = member_vatt_rs(p2u(arg), p2u(expr))?;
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
    rte: *mut sift_abi::PgNode,
    att: i16,
    stats: *mut sift_abi::PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = probe_once_stats_hook_rs(p2u(root), p2u(rte), att, p2u(stats))?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cte_resolve_datum(
    cx: *mut sift_abi::PgNode,
    expr: *const sift_abi::PgNode,
    numeric: bool,
    column: *mut sift_abi::PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = resolve_datum_col_rs(p2u(cx), p2u(expr), numeric, p2u(column))?;
            Ok(())
        })
    }
}
