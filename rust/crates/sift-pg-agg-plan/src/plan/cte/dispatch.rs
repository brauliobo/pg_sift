//! Unified `#[unsafe(no_mangle)]` C-ABI dispatcher (`sift_rs_pl_cte_call`) for
//! `src/host_pg/agg_plan_pg_pl_cte.c`, collapsing 50 micro-FFI exports into ONE
//! single guarded entrypoint.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::cte_fold_driver::run_fold_consts;
use sift_plan_ir::cte_hoist_driver::{
    run_collect_deferred_fences, run_hoist_in_body_and_deps, run_join_needs_deferred_fence,
    run_needs_materialization, run_prepare_safe_queries, run_restore_deferred_fences,
    run_tag_deferred_fences, run_wrap_deferred_fences,
};
use sift_plan_ir::cte_join_order_driver::{run_join_orders_match, run_test_unmapped_cte_scan};
use sift_plan_ir::cte_join_pin_driver::{
    run_mark_join_origins, run_restore_join_origins, run_tag_join_inputs,
};
use sift_plan_ir::cte_policy_driver::{
    run_fact_has_competing_index, run_keep_shared_non_scope_dim,
};
use sift_plan_ir::cte_projection_driver::{run_prepare_filters, run_prune_materialized_outputs};
use sift_plan_ir::cte_props_driver::{
    SPINE_NONEMPTY, run_func_series_nonempty, run_rel_unnullable_in_from, run_series_nonempty_ex,
};
use sift_plan_ir::cte_read_eval_driver::{run_cte_inlined, run_cte_union_all, run_float_agg_ok};
use sift_plan_ir::cte_scan_driver::{
    run_discover_scans, run_lateral_share_eligible, run_move_readers, run_reads_scannable_walk,
};
use sift_plan_ir::cte_scope_driver::{
    run_cte_dimension_candidate, run_cte_quiet_dimension, run_cte_scope_key,
};
use sift_plan_ir::gsets_driver::{run_plain_grouping_sets, run_prune_grouping_sets};
use sift_plan_ir::pg_ast::PgPtr;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::plan::bridge::pg_ast_host::{PgCteHost, pg_list_append};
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
use crate::plan::cte::engines::{pg_cb_rs, run_resolve_rte_values_rows_rs};
use crate::plan::cte::fold::folded_query_cached_rs;
use crate::plan::cte::gsets_prune::window_isolates_key_rs;
use crate::plan::cte::hoist::{
    hit_deferred_fences_rs, is_jsonb_srf_oid_rs, wrap_rte_offset_zero_rs,
};
use crate::plan::cte::lateral::{
    lateral_drop_unused_rs, lateral_inline_laterals_rs, lateral_inline_mappings_rs,
    lateral_place_dimension_unnests_rs, lateral_raising_ok_rs,
};
use crate::plan::cte::leaf::{folded_cache_new, join_origins_new, p_list_free, p_list_vec};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::read::run_cte_readers_raise_alike_rs;
use crate::plan::cte::scan::{
    enter_proof_cx_rs, plan_has_repeated_lateral_work_rs, tuplestore_cost_rs,
};
use crate::plan::cte::tree::{child_cols_read, planner_replaces};

#[inline]
unsafe fn write_ptr<T>(addr: u64, val: T) {
    if addr != 0 {
        // SAFETY: caller passed a valid writable pointer from C.
        unsafe { *(addr as usize as *mut T) = val };
    }
}

#[inline]
unsafe fn read_ptr<T: Copy>(addr: u64) -> T {
    // SAFETY: caller passed a valid readable pointer from C.
    unsafe { *(addr as usize as *const T) }
}

/// Single guarded C -> Rust dispatcher for `src/host_pg/agg_plan_pg_pl_cte.c`.
///
/// # Safety
/// `a` must cover `na` readable `u64` values; `o` must cover at least 8 writable `u64`
/// values (or 4 for `op == 91`); `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pl_cte_call(
    op: u16,
    a: *const u64,
    na: u32,
    o: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `a` has `na` readable elements and `o` has output slots.
        let args = unsafe { opt_slice(a, na as usize) };
        let out_cap = if op == 91 { 4 } else { 8 };
        // SAFETY: caller guarantees `o` has at least `out_cap` writable `u64` slots.
        let out = unsafe { opt_slice_mut(o, out_cap) };
        let g = |i: usize| args.get(i).copied().unwrap_or(0);
        let mut h = PgCteHost;
        match op {
            1 => out[0] = u64::from(adaptive_branch_rs(g(0))),
            2 => out[0] = try_adaptive_key_plan_rs(g(0), g(1), g(2), g(3), g(4))?,
            10 => out[0] = u64::from(derived_col_rs(g(0), g(1), g(2) != 0, g(3))?),
            11 => out[0] = doc_nulls_as_presence_rs(g(0), g(1))?,
            12 => out[0] = u64::from(gen_raises_rs(g(0))?),
            13 => out[0] = u64::from(pg_derived_col_rs(g(0), g(1), g(2) != 0, g(3))?),
            14 => out[0] = u64::from(piped_keeps_fact_rs(g(0))?),
            15 => out[0] = u64::from(plan_column_rs(g(0), g(1), g(2) != 0, g(3))?),
            16 => out[0] = u64::from(plan_doc_column_rs(g(0), g(1), g(2))?),
            17 => out[0] = u64::from(plan_expr_column_rs(g(0), g(1), g(2))?),
            18 => plan_index_rs(g(0), g(1))?,
            19 => out[0] = plan_json_vars_or_test_rs(g(0), g(1), g(2) != 0, g(3) != 0)?,
            20 => out[0] = u64::from(plan_opfamily_rs(g(0), g(1) as i32)),
            21 => out[0] = u64::from(plan_read_column_rs(g(0), g(1), g(2) != 0, g(3))?),
            22 => out[0] = plan_rows_notnull_rs(g(0))?,
            23 => out[0] = u64::from(plan_table_rs(g(0), g(1) as u32)?),
            24 => out[0] = u64::from(plan_unnest_keys_rs(g(0))?),
            25 => out[0] = u64::from(read_numeric_path_rs(g(0), g(1), g(2))?),
            26 => out[0] = u64::from(read_of_rs(g(0), g(1), g(2) != 0, g(3))?),
            27 => out[0] = u64::from(resolve_column_rs(g(0), g(1), g(2) != 0, g(3))?),
            28 => single_refused_rs(g(0))?,
            30 => lateral_drop_unused_rs(g(0))?,
            31 => out[0] = u64::from(lateral_inline_laterals_rs(g(0))?),
            32 => out[0] = u64::from(lateral_inline_mappings_rs(g(0))?),
            33 => out[0] = u64::from(lateral_raising_ok_rs(g(0), g(1) as u32, g(2))?),
            34 => out[0] = u64::from(lateral_place_dimension_unnests_rs(g(0))?),
            35 => run_plain_grouping_sets(&mut h, PgPtr(g(0)))?,
            36 => out[0] = u64::from(run_prune_grouping_sets(&mut h, PgPtr(g(0)))?),
            37 => out[0] = u64::from(window_isolates_key_rs(g(0), g(1) as u32, g(2))?),
            40 => out[0] = run_collect_deferred_fences(&mut h, PgPtr(g(0)), PgPtr(g(1)))?.0,
            41 => {
                let (bms, aout) = child_cols_read(g(0), g(1) as u32, g(2) != 0, g(3), 0, false)?;
                // SAFETY: `g(4)` is `bool *all_out`.
                unsafe { write_ptr::<bool>(g(4), aout) };
                out[0] = bms;
            }
            42 => {
                out[0] = u64::from(run_cte_dimension_candidate(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                )?)
            }
            43 => {
                // SAFETY: `g(2)` and `g(3)` are `&d->has_cte` and `&d->scannable`.
                let mut hc = unsafe { read_ptr::<bool>(g(2)) };
                // SAFETY: `g(3)` is `&d->scannable`.
                let mut sc = unsafe { read_ptr::<bool>(g(3)) };
                let found = run_discover_scans(&mut h, PgPtr(g(0)), PgPtr(g(1)), &mut hc, &mut sc)?;
                // SAFETY: `g(2)` and `g(3)` are writable `&d->has_cte` and `&d->scannable`.
                unsafe {
                    write_ptr::<bool>(g(2), hc);
                    write_ptr::<bool>(g(3), sc);
                }
                out[0] = u64::from(found);
            }
            44 => out[0] = enter_proof_cx_rs(g(0))?,
            45 => {
                out[0] = u64::from(run_fact_has_competing_index(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                )?);
            }
            46 => {
                out[0] = u64::from(run_float_agg_ok(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                    g(2) != 0,
                )?)
            }
            47 => {
                let (ok, res) = run_fold_consts(&mut h, PgPtr(g(0)), 0, 0)?;
                // SAFETY: `g(1)` is `Node **out`.
                unsafe { write_ptr::<*mut c_void>(g(1), res.0 as usize as *mut c_void) };
                out[0] = u64::from(ok);
            }
            48 => out[0] = folded_cache_new()?,
            49 => out[0] = folded_query_cached_rs(g(0), g(1))?,
            50 => out[0] = u64::from(run_func_series_nonempty(&mut h, PgPtr(g(0)))?),
            51 => out[0] = hit_deferred_fences_rs(g(0), g(1) as i32)?,
            52 => {
                let mut hoisted = g(4) as i32;
                run_hoist_in_body_and_deps(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                    PgPtr(g(2)),
                    PgPtr(g(3)),
                    &mut hoisted,
                )?;
                out[0] = hoisted as i64 as u64;
            }
            53 => out[0] = u64::from(run_cte_inlined(&mut h, PgPtr(g(0)))?),
            54 => out[0] = u64::from(run_join_needs_deferred_fence(&mut h, PgPtr(g(0)))?),
            55 | 56 => {
                let (a0, a1, a2, a3, a4) = (PgPtr(g(0)), PgPtr(g(1)), g(2), g(3) != 0, g(4) != 0);
                let ok = if op == 55 {
                    run_keep_shared_non_scope_dim(&mut h, a0, a1, a2 != 0, a3, a4)?
                } else {
                    run_lateral_share_eligible(&mut h, a0, a1, PgPtr(a2), a3, a4)?
                };
                out[0] = u64::from(ok);
            }
            57 => out[0] = run_mark_join_origins(&mut h, PgPtr(g(0)))?.0,
            58 => run_move_readers(&mut h, PgPtr(g(0)))?,
            59 => {
                out[0] = u64::from(run_needs_materialization(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                    g(2) != 0,
                )?)
            }
            60 => out[0] = u64::from(plan_has_repeated_lateral_work_rs(g(0), g(1))?),
            61 => out[0] = u64::from(planner_replaces(g(0))?),
            62 => {
                let items = run_prepare_filters(&mut h, PgPtr(g(0)), g(1) != 0)?;
                let mut pl = PgPtr::default();
                for it in items {
                    pl = pg_list_append(pl, it)?;
                }
                out[0] = pl.0;
            }
            63 => {
                let res = run_prepare_safe_queries(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                    PgPtr(g(2)),
                    PgPtr(g(3)),
                    g(4) != 0,
                    PgPtr(g(5)),
                )?;
                if let Some((es, fwr)) = res {
                    // SAFETY: `g(6)` is `List **eval_safe`, `g(7)` is `bool *force_where_raises`.
                    unsafe {
                        write_ptr::<*mut c_void>(g(6), es.0 as usize as *mut c_void);
                        write_ptr::<bool>(g(7), fwr);
                    }
                    out[0] = 1;
                } else {
                    out[0] = 0;
                }
            }
            64 => out[0] = u64::from(probe_once_begin_rs()?),
            65 => probe_once_end_rs(g(0) != 0)?,
            66 => out[0] = u64::from(probe_once_open_rs()),
            67 => out[0] = u64::from(run_prune_materialized_outputs(&mut h, PgPtr(g(0)))?),
            68 => {
                let (ok, new_l) = run_quals_ec_safe_seen_rs(g(0), g(1) as u8, 0)?;
                p_list_free(new_l);
                out[0] = u64::from(ok);
            }
            69 => {
                out[0] = u64::from(run_cte_quiet_dimension(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                    PgPtr(g(2)),
                    PgPtr(g(3)),
                    PgPtr(g(4)),
                )?);
            }
            70 => {
                let res = run_cte_readers_raise_alike_rs(
                    g(0),
                    g(1),
                    g(2),
                    g(3),
                    g(4) as u32,
                    g(5) as i32,
                    g(7),
                    g(8) != 0,
                    g(10) != 0,
                    g(11) != 0,
                    g(12) != 0,
                    g(13) != 0,
                )?;
                // SAFETY: caller passed optional output pointers from `sift_cte_readers_raise_alike`.
                unsafe {
                    if res.ok {
                        write_ptr::<i32>(g(6), res.copies);
                        write_ptr::<bool>(g(9), res.serial_append);
                        if g(10) != 0 {
                            let prev = read_ptr::<bool>(g(10));
                            write_ptr::<bool>(g(10), prev || res.full_join_order);
                        }
                        write_ptr::<*mut c_void>(g(12), res.fence_rtes as usize as *mut c_void);
                        write_ptr::<*mut c_void>(
                            g(13),
                            res.deferred_fence_rtes as usize as *mut c_void,
                        );
                    }
                    if res.keep_mat {
                        write_ptr::<*mut c_void>(g(11), res.mat_barriers as usize as *mut c_void);
                    }
                }
                out[0] = u64::from(res.ok);
            }
            71 => {
                let (sc, ma, cp, rs) =
                    run_reads_scannable_walk(&mut h, PgPtr(g(0)), PgPtr(g(1)), PgPtr(g(2)))?;
                // SAFETY: `g(3..7)` point to `ScanWalk` output fields.
                unsafe {
                    write_ptr::<bool>(g(3), sc);
                    write_ptr::<bool>(g(4), ma);
                    write_ptr::<i32>(g(5), cp);
                    write_ptr::<bool>(g(6), rs);
                }
                out[0] = 0;
            }
            72 => {
                let oq = p_list_vec(g(2));
                let rows = run_resolve_rte_values_rows_rs(g(0), g(1), &oq, g(3) as i32)?;
                // SAFETY: `g(4)` is `List **rows_out`.
                unsafe { write_ptr::<*mut c_void>(g(4), rows as usize as *mut c_void) };
                out[0] = u64::from(rows != 0);
            }
            73 => match g(1) {
                0 => run_restore_deferred_fences(&mut h, PgPtr(g(0))),
                1 => run_tag_deferred_fences(&mut h, PgPtr(g(0)), PgPtr(g(2))),
                _ => run_wrap_deferred_fences(&mut h, PgPtr(g(0)), PgPtr(g(2)))?,
            },
            74 => {
                if g(2) == 0 {
                    run_restore_join_origins(&mut h, PgPtr(g(0)), PgPtr(g(1)))?;
                } else {
                    run_tag_join_inputs(&mut h, PgPtr(g(0)), PgPtr(g(1)))?;
                }
            }
            75..=77 => {
                let (p0, p1) = (PgPtr(g(0)), PgPtr(g(1)));
                let ok = match op {
                    75 => run_join_orders_match(&mut h, p0, p1, PgPtr(g(2)), g(3) != 0)?,
                    76 => run_cte_scope_key(&mut h, p0, p1, PgPtr(g(2)), PgPtr(g(3)), PgPtr(g(4)))?,
                    _ => run_series_nonempty_ex(&mut h, p0, p1, SPINE_NONEMPTY, PgPtr::default())?,
                };
                out[0] = u64::from(ok);
            }
            78 => out[0] = tuplestore_cost_rs(g(0), g(1))?.to_bits(),
            79 => out[0] = u64::from(run_cte_union_all(&mut h, PgPtr(g(0)))?),
            80 => out[0] = u64::from(is_jsonb_srf_oid_rs(g(0) as u32)?),
            81 => {
                let (ok, res) = run_fold_consts(&mut h, PgPtr(g(0)), 2, g(1) as i32)?;
                out[0] = u64::from(ok);
                out[1] = res.0;
            }
            82 => out[0] = u64::from(run_rel_unnullable_in_from(&h, PgPtr(g(0)), g(1) as u32)),
            83 => {
                let (att, ty) = member_vatt_rs(g(0), g(1))?;
                out[0] = att as i64 as u64;
                out[1] = u64::from(ty);
            }
            84 => out[0] = u64::from(probe_once_stats_hook_rs(g(0), g(1), g(2) as i16, g(3))?),
            88 => out[0] = u64::from(resolve_datum_col_rs(g(0), g(1), g(2) != 0, g(3))?),
            89 => wrap_rte_offset_zero_rs(g(0))?,
            90 => {
                let orig = join_origins_new()?;
                out[0] = u64::from(run_test_unmapped_cte_scan(
                    &mut h,
                    PgPtr(g(0)),
                    PgPtr(g(1)),
                    PgPtr(orig),
                )?);
            }
            91 => {
                let r = pg_cb_rs(g(1) as u32, g(2), g(3), g(4) as i32)?;
                out[..4].copy_from_slice(&r);
            }
            _ => {
                return Err(SiftError::InvalidParam {
                    msg: format!("unknown pl_cte op {op}"),
                });
            }
        }
        Ok(())
    })
}
