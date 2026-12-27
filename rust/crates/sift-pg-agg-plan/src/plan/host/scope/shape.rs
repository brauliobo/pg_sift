//! Rust handlers for slimmed `agg_plan_pg_bridge.c` ops `300..=303`
//! (`ap_d_unnest_plan`, `ap_d_pl_cte_pred`, `ap_d_pl_cte_cols`, `ap_d_pl_cte_host`).
#![cfg(feature = "host-pg")]

use crate::hooks::sift_col_eq_pred;
use crate::plan::host::inlines::{extern_param, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, fd_addr, fd_batch, fd_get, fd_set_batch, list_length, list_ptr, read, struct_size,
};
use crate::plan::host::fields::*;

use crate::hooks::sift_agg_placeholder_is_expr;
use crate::hooks::sift_dkey_datum_type;
use crate::hooks::sift_store_ops_for_oid;
use crate::hooks::sift_text_bytes_equal;
use crate::ile::call_raises::agg_rte_raises_itself;
use crate::ile::call_raises_ops::agg_query_derives_raising;
use crate::ile::call_raises_ops::agg_type_user_compared;
use crate::ile::exists_split::sift_agg_exists_filters_late;
use crate::ile::exists_split::sift_agg_exists_split_values;
use crate::ile::exists_split::sift_agg_exists_test_dim_of;
use crate::ile::exists_split::sift_agg_exists_test_dim_of_sp;
use crate::ile::jsonb::sift_agg_has_jsonb_srf;
use crate::ile::jsonb::sift_agg_quiet_param;
use crate::ile::jsonb::sift_agg_strip_checked_jsonb_srfs;
use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
use crate::ile::jsonb_exact::sift_agg_cte_body_exact_bounded;
use crate::ile::keys_src::sift_agg_plan_bind;
use crate::ile::keys_src::sift_agg_rel_sources_alloc;
use crate::ile::safety::agg_aggref_raises;
use crate::ile::safety::agg_aggref_trans_raises;
use crate::ile::safety::agg_planned_rinfos_may_raise;
use crate::ile::safety::agg_query_reads_rls;
use crate::ile::safety::agg_query_rte_has_rls;
use crate::ile::safety::agg_query_sorts_raise;
use crate::ile::safety::agg_sort_raises;
use crate::ile::unique_key::sift_agg_rel_unique_on;
use crate::ile::unique_key::sift_agg_unique_key;
use crate::ile::util::sift_agg_rel_card_leaf;
use crate::ile::util::sift_agg_rel_card_view;
use crate::plan::bridge::ast_helpers::sift_agg_add_nulling_relids;
use crate::plan::bridge::ast_helpers::sift_agg_collect_sublinks;
use crate::plan::bridge::ast_helpers::sift_agg_ptrs_to_list;
use crate::plan::bridge::ast_helpers::sift_agg_single_rel_query;
use crate::plan::bridge::shells_spill::sift_agg_elems_rte;
use crate::plan::bridge::shells_spill::sift_agg_elems_seed;
use crate::plan::cte::cols_api::{plan_column_rs, plan_doc_column_rs, plan_read_column_rs};
use crate::plan::expr::coalesce::sift_agg_jsonb_number_cast;
use crate::plan::fuse::exec_safety::agg_lookup_skip_unsafe;
use crate::plan::fuse::exec_safety::sift_agg_subplan_is_quiet;
use crate::plan::node::datum::sift_agg_key_generic;
use crate::plan::node::datum::type_generic;
use crate::plan::pb::exports::part2::sift_agg_cte_root;
use crate::plan::pb::exports::part2::sift_agg_native_read_cost;
use crate::plan::pb::exports::part2::sift_cte_resolve_values_rtes;
use crate::plan::pb::exports::part2::sift_gset_having_safe;
use crate::plan::pb::exports::part2::sift_gset_strip_bounded_arith;
use crate::plan::pb::exports::part3::sift_agg_scope_spec_unpack;
use crate::plan::pb::exports::part3::sift_agg_tests_split;
use crate::plan::pb::exports::sift_agg_arm_refused_rows;
use crate::plan::pb::exports::sift_agg_const_array_len;
use crate::plan::pb::exports::sift_agg_group_exprs_of;
use crate::plan::pb::exports::sift_agg_plan_base_relids;
use crate::plan::pb::exports::sift_agg_plan_fact_ok;
use crate::plan::pb::exports::sift_agg_plan_query_ok;
use crate::plan::pb::exports::sift_agg_refuse;
use crate::plan::qual::exports::sift_agg_doc_chain;
use crate::plan::qual::exports::sift_agg_expr_has_jsonb;
use crate::plan::qual::exports::sift_agg_json_member;
use crate::plan::qual::exports::sift_agg_json_text_unambiguous;
use crate::plan::qual::exports::sift_agg_rel_leaves;
use crate::plan::qual::filter::sift_agg_doc_present_var;
use crate::plan::qual::filter::sift_agg_guarded_qual;
use crate::plan::qual::scan_bounds::sift_agg_cells_month_key_ok;
use crate::plan::qual::scan_bounds::sift_agg_cells_vqual_dict_var;
use crate::plan::qual::scan_bounds::sift_agg_table_elems_seed;
use crate::plan::qual::scan_bounds::sift_agg_two_const_double;
use crate::plan::rewrites::plan_core::sift_agg_add_join_path;
use crate::plan::s1::exports::sift_agg_case_count_pred;
use crate::plan::s1::exports::sift_agg_pgexpr_exec;
use crate::plan::s1::exports::sift_vn_rewrite_aggs_opts;
use crate::plan::s1::exports::sift_vn_rewrite_target_opts;
use crate::plan::scope::route_cache::sift_agg_scope_route_free;
use crate::plan::spill::ht_pg::genkey_supported;
use crate::plan::star::plan::sift_agg_star_column;
use crate::plan::star::plan::sift_agg_star_joined_col;
use crate::plan::tail::key_push::sift_agg_distinct_tests;
use crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case;
use crate::plan::tail::placeholder::sift_agg_cte_drop_restated;
use crate::plan::tail::rows_out::sift_agg_placeholder_above_join;
use crate::plan::tail::rows_out::sift_agg_placeholder_below_join;
use crate::plan::tail::rows_out::sift_agg_placeholder_strip;
use crate::plan::tail::rows_out::sift_agg_placeholder_unwrap;
use crate::plan::tail::rows_out::sift_agg_placeholder_values;
use crate::plan::unnest::elements::sift_agg_elem_reads_as_vars;
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_vatt;
use crate::plan::unnest::jsonb_seed::sift_agg_unnest_column;
use safety_pred::agg_cte_query_may_raise;
use safety_pred::agg_cte_query_may_raise_except;
use safety_pred::agg_node_alone;
use safety_pred::agg_node_has_outer_ref;
use safety_pred::agg_node_nonstrict;
use safety_pred::agg_node_quiet;
use safety_pred::agg_op_strategy;
use safety_pred::agg_query_dropped_may_raise;
use safety_pred::agg_query_has_outer_refs;
use safety_pred::agg_unplanned_node_may_raise;
use safety_pred::initplan_of;
use safety_pred::initplan_ok;

use crate::plan::host::externs::IndexGetRelation;

pub fn unnest_plan(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    match sub {
        1 => {
            let p = pg_leaf::alloc_zero(struct_size(SZ_AGGPLAN))?;
            fd_set_batch(
                p,
                [
                    (FD_AGGPLAN_ROOT, p2u(a.p[0])),
                    (FD_AGGPLAN_REL, p2u(a.p[1])),
                    (FD_AGGPLAN_PG_INPUT, p2u(a.p[2])),
                    (FD_AGGPLAN_OUT, p2u(a.p[3])),
                ],
            );
            a.p[0] = p;
        }
        2 => {
            let mut n: c_int = 0;
            a.p[0] = u2p(invoke::call!(
                sift_agg_rel_sources_alloc,
                ptr_ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1]),
                p2u((&mut n as *mut c_int).cast())
            )?);
            a.i[0] = i64::from(n);
        }
        4 => {
            invoke::source_close(p2u(a.p[0]), u64::from(a.i[0] != 0))?;
        }
        5 => {
            invoke::call!(
                sift_agg_add_join_path,
                void_ptr_ptr_ptr_ptr_f64_f64_f64,
                p2u(a.p[0]),
                p2u(a.p[1]),
                p2u(a.p[2]),
                p2u(a.p[3]),
                a.d[0].to_bits(),
                a.d[1].to_bits(),
                a.d[2].to_bits()
            )?;
        }
        6 => {
            let mut att: c_int = 0;
            a.p[0] = u2p(invoke::call!(
                sift_agg_doc_present_var,
                ptr_ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1]),
                p2u((&raw mut att).cast())
            )?);
            a.i[0] = i64::from(att);
        }
        8 => {
            let (mut v, mut k) = (ptr::null::<c_void>(), ptr::null::<c_void>());
            a.u[0] = invoke::call!(
                sift_agg_json_member,
                bool_ptr_bool_ptr_ptr,
                p2u(a.p[0]),
                u64::from(a.i[0] != 0),
                p2u((&mut v as *mut *const c_void).cast()),
                p2u((&mut k as *mut *const c_void).cast())
            )?;
            a.p[0] = v.cast_mut();
            a.p[1] = k.cast_mut();
        }
        9 => match a.i[0] {
            0 => a.u[0] = u64::from(crate::plan::pb::refuse::arms_noted()),
            1 => {
                invoke::call!(
                    sift_agg_arm_refused_rows,
                    void_ptr_u32_ptr_f64,
                    p2u(a.p[1]),
                    a.u[1],
                    p2u(a.p[0]),
                    a.d[0].to_bits()
                )?;
            }
            2 => {
                crate::plan::cte::cols_api::single_refused_rs(p2u(a.p[0]))?;
            }
            _ => {
                invoke::call!(
                    sift_agg_refuse,
                    void_ptr_u32_ptr_f64_f64,
                    p2u(a.p[0]),
                    a.u[1],
                    p2u(a.p[1]),
                    a.d[0].to_bits(),
                    a.d[1].to_bits()
                )?;
            }
        },
        10 => {
            let [p0, p1] = [p2u(a.p[0]), p2u(a.p[1])];
            if a.i[0] == 15 {
                a.p[0] = u2p(invoke::call!(initplan_of, ptr_ptr_ptr, p0, p1)?);
            } else {
                a.u[0] = match a.i[0] {
                    0 => u64::from(safety_pred::node_may_raise_impl(p0 as *mut _)?),
                    1 => invoke::call!(agg_node_quiet, bool_ptr, p0)?,
                    2 => invoke::call!(agg_node_alone, bool_ptr, p0)?,
                    3 => u64::from(safety_pred::node_has_extern_param_impl(p0 as *mut _)?),
                    4 => invoke::call!(agg_node_has_outer_ref, bool_ptr_int, p0, a.i[1] as u64)?,
                    5 => invoke::call!(agg_op_strategy, int_u32_u32, a.u[1], a.u[2])?,
                    6 => u64::from(safety_pred::planned_expr_may_raise_after_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                        core::ptr::null_mut(),
                    )?),
                    7 => invoke::call!(agg_planned_rinfos_may_raise, bool_ptr_ptr, p0, p1)?,
                    8 => u64::from(safety_pred::planned_virtual_opt_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                        false,
                    )?),
                    9 => u64::from(safety_pred::query_expr_may_raise_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                    )?),
                    10 => u64::from(safety_pred::query_qual_may_raise_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                    )?),
                    11 => invoke::call!(agg_query_has_outer_refs, bool_ptr, p0)?,
                    12 => invoke::call!(agg_query_reads_rls, bool_ptr, p0)?,
                    13 => invoke::call!(agg_query_rte_has_rls, bool_ptr_ptr, p0, p1)?,
                    14 => invoke::call!(
                        agg_lookup_skip_unsafe,
                        bool_ptr_bool_ptr,
                        p0,
                        u64::from(a.i[1] != 0),
                        p1
                    )?,
                    _ => invoke::call!(initplan_ok, bool_ptr_ptr, p0, p1)?,
                };
            }
        }
        11 => match a.i[0] {
            0 => {
                let mut o = ptr::null::<c_void>();
                a.p[0] = u2p(invoke::call!(
                    sift_agg_case_count_pred,
                    ptr_ptr_bool_ptr,
                    p2u(a.p[0]),
                    u64::from(a.i[1] != 0),
                    p2u((&mut o as *mut *const c_void).cast())
                )?);
                a.p[1] = o.cast_mut();
            }
            1 => {
                a.u[0] = invoke::call!(
                    sift_agg_cells_month_key_ok,
                    bool_ptr_int,
                    p2u(a.p[0]),
                    a.i[1] as u64
                )?
            }
            2 => {
                a.p[0] = u2p(invoke::call!(
                    sift_agg_cells_vqual_dict_var,
                    ptr_ptr,
                    p2u(a.p[0])
                )?)
            }
            3 => {
                let mut d = 0.0f64;
                a.u[0] = invoke::call!(
                    sift_agg_two_const_double,
                    bool_ptr_ptr,
                    p2u(a.p[0]),
                    p2u((&mut d as *mut f64).cast())
                )?;
                a.d[0] = d;
            }
            4 => a.u[0] = invoke::call!(sift_agg_const_array_len, int_ptr, p2u(a.p[0]))?,
            5 => {
                a.u[0] = invoke::call!(
                    sift_col_eq_pred,
                    bool_int_ptr_ptr_ptr,
                    a.i[1] as u64,
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    p2u(a.p[2])
                )?
            }
            6 => a.d[0] = crate::plan::pb::read::sift_agg_fetch_cost(a.i[1] != 0),
            7 => {
                a.d[0] = f64::from_bits(invoke::call!(
                    sift_agg_native_read_cost,
                    f64_ptr_ptr,
                    p2u(a.p[0]),
                    p2u(a.p[1])
                )?)
            }
            9 => {
                a.p[0] = u2p(invoke::call!(
                    sift_agg_rel_card_view,
                    ptr_u32_bool,
                    a.u[1],
                    u64::from(a.i[1] != 0)
                )?)
            }
            10 | 11 => {
                a.u[0] = invoke::call!(sift_agg_rel_card_leaf, int_u32_int, a.u[1], a.i[1] as u64)?
            }
            _ => return Ok(false),
        },
        12 => {
            let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];

            let pair = |target| invoke::ptr_ptr_ptr(target, p0, p1).map(u2p);
            match a.u[1] {
                11 => a.p[0] = u2p(invoke::call!(sift_agg_exists_split_values, ptr_ptr, p0)?),
                12 => {
                    let dm = u2p(p2u(fd_addr(a.p[0], FD_SIFTAGGJOINSHAPE_DIM))
                        + (a.i[0] as u64) * struct_size(SZ_SIFTAGGJOINDIM));
                    a.p[0] = u2p(fd_get(dm, FD_SIFTAGGJOINDIM_ON));
                }
                15 => a.p[0] = u2p(invoke::source_open(a.u[2], u64::from(a.i[0] != 0))?),
                17 => a.u[0] = invoke::call!(sift_agg_plan_bind, bool_ptr_ptr_ptr, p0, p1, p2)?,
                18 => {
                    a.u[0] = u64::from(crate::plan::rewrites::plan_core::compile_on_impl(
                        p0 as *mut _,
                        p1,
                        p2,
                    )?)
                }
                20 => a.u[0] = invoke::call!(sift_agg_plan_fact_ok, bool_ptr_ptr, p0, p1)?,
                21 => a.u[0] = invoke::call!(sift_agg_plan_query_ok, bool_ptr_ptr, p0, p1)?,
                22 => {
                    a.p[0] = u2p(invoke::call!(
                        sift_agg_plan_base_relids,
                        ptr_ptr_ptr,
                        p0,
                        p1
                    )?)
                }
                23 => a.p[0] = u2p(invoke::call!(sift_agg_group_exprs_of, ptr_ptr, p0)?),
                24 => a.p[0] = crate::ile::host_spec::ext_new_impl()?.cast(),
                25 => a.u[0] = u64::from(plan_column_rs(p0, p1, a.i[0] != 0, p2)?),
                26 => a.u[0] = u64::from(plan_read_column_rs(p0, p1, a.i[0] != 0, p2)?),
                27 => a.u[0] = u64::from(plan_doc_column_rs(p0, p1, p2)?),
                28 => a.u[0] = invoke::call!(sift_agg_star_column, bool_ptr_ptr_ptr, p0, p1, p2)?,
                29 => {
                    a.p[0] = u2p(crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
                        p0,
                        p1,
                        a.i[0] != 0,
                        true,
                    )?)
                }
                30 => {
                    a.u[0] = invoke::call!(
                        sift_agg_rel_unique_on,
                        bool_ptr_int_ptr,
                        p0,
                        a.i[0] as u64,
                        p1
                    )?
                }
                31 => {
                    a.u[0] = invoke::call!(
                        sift_agg_unique_key,
                        bool_u32_u32_int_int_ptr,
                        a.u[2],
                        a.u[3],
                        a.i[0] as u64,
                        a.i[1] as u64,
                        p0
                    )?
                }
                32 => a.p[0] = u2p(invoke::call!(sift_agg_cte_root, ptr_ptr_ptr, p0, p1)?),
                33 => a.u[0] = invoke::call!(sift_agg_is_lateral_arm_case, bool_ptr_ptr, p0, p1)?,
                34 => {
                    let mut out = ptr::null_mut::<c_void>();
                    a.u[0] = invoke::call!(
                        sift_agg_placeholder_values,
                        bool_ptr_ptr_ptr,
                        p0,
                        p1,
                        p2u((&mut out as *mut *mut c_void).cast())
                    )?;
                    a.p[2] = out;
                }
                35 => a.p[0] = u2p(invoke::call!(sift_agg_placeholder_strip, ptr_ptr, p0)?),
                36 => a.p[0] = pair(sift_agg_placeholder_unwrap as *mut _)?,
                37 => a.u[0] = invoke::call!(sift_agg_placeholder_is_expr, bool_ptr_ptr, p0, p1)?,
                38 => {
                    a.p[0] = u2p(invoke::call!(
                        sift_vn_rewrite_target_opts,
                        ptr_ptr_bool,
                        p0,
                        1
                    )?)
                }
                39 => {
                    a.p[0] = u2p(invoke::call!(
                        sift_vn_rewrite_aggs_opts,
                        ptr_ptr_bool,
                        p0,
                        1
                    )?)
                }
                41 => a.p[0] = pair(sift_agg_exists_test_dim_of as *mut _)?,
                42 => a.p[0] = pair(sift_agg_exists_test_dim_of_sp as *mut _)?,
                43 => a.u[0] = invoke::call!(sift_agg_exists_filters_late, bool_ptr_ptr, p0, p1)?,
                44 => {
                    a.p[0] = u2p(invoke::call!(
                        sift_agg_guarded_qual,
                        ptr_ptr_ptr_ptr,
                        p0,
                        p1,
                        p2
                    )?)
                }
                45 => a.p[0] = pair(sift_agg_strip_safe_json_casts as *mut _)?,
                48 => a.u[0] = invoke::call!(sift_agg_json_text_unambiguous, bool_ptr, p0)?,
                49 => a.u[0] = invoke::call!(sift_agg_elems_rte, bool_ptr_ptr_ptr, p0, p1, p2)?,
                50 => {
                    a.u[0] = invoke::call!(
                        sift_agg_elems_seed,
                        bool_ptr_ptr_ptr_int_ptr,
                        p0,
                        p1,
                        p2,
                        a.i[0] as u64,
                        p3
                    )?
                }
                51 => {
                    a.u[0] = invoke::call!(
                        sift_agg_table_elems_seed,
                        bool_ptr_ptr_ptr_ptr,
                        p0,
                        p1,
                        p2,
                        p3
                    )?
                }
                52 => a.p[0] = u2p(invoke::call!(sift_agg_distinct_tests, ptr_ptr, p0)?),
                54 => {
                    a.p[0] = u2p(invoke::call!(
                        sift_agg_single_rel_query,
                        ptr_ptr_ptr_ptr_ptr,
                        p0,
                        p1,
                        p2,
                        p3
                    )?)
                }
                58 => a.u[0] = invoke::call!(sift_text_bytes_equal, bool_u32, a.u[2])?,
                59 => a.u[0] = u64::from(crate::plan::node::datum::type_native(a.u[2] as u32)?),
                _ => a.u[0] = invoke::call!(sift_agg_key_generic, bool_ptr_ptr, p0, p1)?,
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn cte_predicate(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p1, p2, p3, p4, p5] = [
        p2u(a.p[0]),
        p2u(a.p[1]),
        p2u(a.p[2]),
        p2u(a.p[3]),
        p2u(a.p[4]),
    ];
    a.u[0] = match a.u[0] {
        7 => invoke::call!(agg_query_sorts_raise, bool_ptr, p1)?,
        8 => invoke::call!(agg_query_derives_raising, bool_ptr, p1)?,
        9 => invoke::call!(agg_query_dropped_may_raise, bool_ptr_ptr, p1, p2)?,
        13 => u64::from(safety_pred::query_one_row_impl(p1 as *mut _)?),
        14 => u64::from(safety_pred::query_has_extern_param_impl(p1 as *mut _)?),
        15 => invoke::call!(agg_cte_query_may_raise, bool_ptr, p1)?,
        16 => invoke::call!(agg_cte_query_may_raise_except, bool_ptr_ptr, p1, p2)?,
        17 => u64::from(safety_pred::cte_body_expr_may_raise_stack_impl(
            p1 as *mut _,
            p2 as *mut _,
            p3 as *mut _,
            p4 as *mut _,
            a.u[1] != 0,
        )?),
        18 => invoke::call!(agg_aggref_raises, bool_ptr, p1)?,
        19 => invoke::call!(agg_aggref_trans_raises, bool_ptr, p1)?,
        20 => u64::from(safety_pred::limit_raises_impl(p1 as *mut _)?),
        21 => invoke::call!(agg_rte_raises_itself, bool_ptr, p1)?,
        23 => u64::from(safety_pred::has_any_param_impl(p1 as *mut _)?),
        24 => u64::from(safety_pred::node_has_exec_param_impl(p1 as *mut _)?),
        25 => invoke::call!(agg_unplanned_node_may_raise, bool_ptr, p1)?,
        26 => invoke::call!(agg_type_user_compared, bool_u32, a.u[1])?,
        27 => invoke::call!(agg_sort_raises, bool_ptr_ptr, p1, p2)?,
        28 => u64::from(safety_pred::planned_expr_may_raise_impl(
            p1 as *mut _,
            p2 as *mut _,
        )?),
        30 => crate::plan::bridge::ast_helpers::plain_var_impl(p1),
        31 => crate::plan::bridge::ast_helpers::ungroup_expr_impl(p1, p2)?,
        32 => u64::from(crate::plan::bridge::ast_helpers::has_outer_vars_impl(
            p1,
            a.i[0] as i32,
        )?),
        33 => invoke::call!(sift_agg_has_jsonb_srf, bool_ptr, p1)?,
        34 => invoke::call!(
            sift_agg_cte_body_exact_bounded,
            bool_ptr_ptr_ptr,
            p1,
            p2,
            p3
        )?,
        35 => invoke::call!(sift_agg_cte_drop_restated, bool_ptr_ptr, p1, p2)?,
        36 => invoke::call!(sift_agg_subplan_is_quiet, bool_ptr_ptr, p1, p2)?,
        37 => invoke::call!(sift_gset_having_safe, bool_ptr, p1)?,
        38 => invoke::call!(sift_gset_strip_bounded_arith, ptr_ptr_ptr, p1, p2)?,
        39 => invoke::call!(sift_agg_collect_sublinks, ptr_ptr_int, p1, a.i[0] as u64)?,
        48 => invoke::call!(sift_agg_expr_has_jsonb, bool_ptr, p1)?,
        49 => u64::from(sift_agg_jsonb_number_cast(a.u[1] as u32)),
        50 => match a.u[1] as u32 {
            21 | 23 | 1082 => 1,
            20 | 1114 | 1184 | 1700 => 2,
            700 | 701 => 3,
            16 => 4,
            25 | 1043 => 5,
            _ => 0,
        },
        51 => invoke::call!(sift_agg_placeholder_above_join, ptr_ptr, p1)?,
        52 => invoke::call!(sift_agg_placeholder_below_join, bool_ptr, p1)?,
        56 => invoke::call!(sift_agg_pgexpr_exec, bool_ptr, p1)?,
        57 => invoke::call!(sift_agg_elem_reads_as_vars, ptr_ptr_ptr, p1, p2)?,
        58 => invoke::call!(sift_agg_tests_split, ptr_ptr_ptr, p1, p2)?,
        59 => invoke::call!(sift_agg_rel_leaves, ptr_ptr, p1)?,
        100 => invoke::call!(sift_agg_ptrs_to_list, ptr_ptr_u32, p1, a.u[1])?,
        112 => invoke::call!(agg_node_nonstrict, bool_ptr, p1)?,
        116 => {
            u64::from(crate::plan::node::datum::type_native(a.u[1] as u32)?)
                | (u64::from(type_generic(a.u[1] as u32)?) << 1)
                | (u64::from(sift_dkey_datum_type(a.u[1] as u32)) << 2)
                | (u64::from(genkey_supported(a.u[1] as u32)?) << 3)
        }
        133 => p2u(extern_param(1, a.u[1], a.i[0] as u64, a.u[2])?),
        138 => crate::plan::bridge::pg_ops::make_rtr(a.u[1] as u32)?,
        139 => crate::plan::bridge::ast_helpers::case_when_impl(p1, p2)?,
        140 => invoke::call!(
            sift_agg_single_rel_query,
            ptr_ptr_ptr_ptr_ptr,
            p1,
            0,
            p2,
            p3
        )?,
        141 => invoke::call!(sift_agg_quiet_param, ptr_ptr, p1)?,
        148 => invoke::call!(
            sift_store_ops_for_oid,
            ptr_u32_bool,
            a.u[1],
            u64::from(a.u[2] != 0)
        )?,
        162 => invoke::call!(sift_cte_resolve_values_rtes, ptr_ptr_ptr, p1, p2)?,
        163 => {
            invoke::call!(
                sift_agg_add_nulling_relids,
                void_ptr_u32_ptr,
                p1,
                a.u[1],
                p2
            )?;
            0
        }
        164 => {
            invoke::call!(
                sift_agg_strip_checked_jsonb_srfs,
                void_ptr_ptr_ptr_ptr_ptr,
                p1,
                p2,
                p3,
                p4,
                p5
            )?;
            0
        }
        166 => {
            u64::from(crate::ile::keys_src::rel_scannable_impl(a.u[1] as u32)?)
                | (u64::from(crate::ile::safety::relid_has_rls_impl(a.u[1] as u32)?) << 1)
        }
        _ => return Ok(false),
    };
    Ok(true)
}

pub fn cte_columns(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p, co, e] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2])];
    a.u[0] = match a.u[0] {
        1 => u64::from(
            invoke::call!(sift_agg_star_column, bool_ptr_ptr_ptr, p, e, co)? != 0
                || invoke::call!(sift_agg_unnest_column, bool_ptr_ptr_ptr, p, e, co)? != 0,
        ),
        3 => invoke::call!(
            sift_agg_star_joined_col,
            bool_ptr_ptr_bool_ptr,
            p,
            e,
            u64::from(a.u[1] != 0),
            co
        )?,
        8 => {
            let mut path = ptr::null_mut::<c_void>();
            let dc = invoke::call!(
                sift_agg_doc_chain,
                ptr_ptr_ptr,
                e,
                p2u((&mut path as *mut *mut c_void).cast())
            )?;
            a.u[1] = p2u(path);
            dc
        }
        9 => {
            let mut at: c_int = 0;
            invoke::call!(
                sift_agg_doc_present_var,
                ptr_ptr_ptr_ptr,
                p,
                e,
                p2u((&mut at as *mut c_int).cast())
            )?
        }
        10 => invoke::call!(sift_agg_unnest_column, bool_ptr_ptr_ptr, p, e, co)?,
        12 => invoke::call!(sift_agg_unnest_test_vatt, int_ptr_ptr, p, e)?,
        _ => return Ok(false),
    };
    Ok(true)
}

pub fn cte_host(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match a.u[0] {
        0 => {
            let cs = a.p[0];
            let has_spec = ((inspect::method_flags(cs) >> 2) & 1) != 0;
            let is_sc = ((inspect::method_flags(cs) >> 1) & 1) != 0;
            let cp = u2p(fd_get(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE));
            let mut oids = ptr::null_mut::<c_void>();
            if has_spec {
                let sp = crate::ile::host_spec::spec_unpack_impl(cp, core::ptr::null_mut())?.cast();
                let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
                if rid != 0 {
                    let h = invoke::call!(IndexGetRelation, u32_u32_bool, rid, 0)?;
                    oids = pg_leaf::append_oid(oids, h)?;
                }
                let [ext, rt] = fd_batch(sp, [FD_SIFTAGGSPEC_EXT, FD_SIFTAGGSPEC_ROUTE]);
                if ext != 0 {
                    let _ = pg_leaf::free(u2p(ext))?;
                }
                if rt != 0 {
                    invoke::call!(sift_agg_scope_route_free, void_ptr, rt)?;
                }
                let _ = pg_leaf::free(sp)?;
            } else if is_sc && !cp.is_null() {
                let scs = u2p(list_ptr(cp, 0));
                for i in 0..list_length(scs) as i64 {
                    let us = u2p(invoke::call!(
                        sift_agg_scope_spec_unpack,
                        ptr_ptr,
                        list_ptr(scs, i)
                    )?);
                    let rid = fd_get(us, FD_SCOPESPEC_RELID);
                    if rid != 0 {
                        let h = invoke::call!(IndexGetRelation, u32_u32_bool, rid, 0)?;
                        oids = pg_leaf::append_oid(oids, h)?;
                    }
                }
            }
            a.p[0] = oids;
        }
        17 => {
            let p = a.p[0];
            if a.u[1] == 1 {
                read_fields!(
                    p,
                    rt = FD_AGGPLAN_ROOT,
                    rl = FD_AGGPLAN_REL,
                    wa = FD_AGGPLAN_WHY_AT
                );
                let relid_i = read::relopt_relid(rl);
                let ra = pg_leaf::planner_rte(u2p(rt), relid_i)?;
                let rid = fd_get(ra, FD_RANGETBLENTRY_RELID);
                let mut ex = ptr::null_mut::<c_void>();
                invoke::call!(
                    sift_agg_placeholder_values,
                    bool_ptr_ptr_ptr,
                    p2u(p),
                    wa,
                    p2u((&mut ex as *mut *mut c_void).cast())
                )?;
                pg_leaf::ast_change_vars(ex, relid_i, 1, 0)?;
                let dp = pg_leaf::deparse(ex, rid, 0, 0)?;
                a.p[0] = dp;
            } else {
                let [why, rl] = fd_batch(p, [FD_AGGPLAN_WHY, FD_AGGPLAN_REL]);
                let tup = fd_get(u2p(rl), FD_RELOPTINFO_TUPLES);
                invoke::call!(
                    sift_agg_arm_refused_rows,
                    void_ptr_u32_ptr_f64,
                    p2u(c"single".as_ptr().cast()),
                    why,
                    p2u(a.p[1]),
                    tup
                )?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

use crate::ile::safety_pred;
