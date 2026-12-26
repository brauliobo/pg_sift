//! Rust handlers for slimmed `agg_plan_pg_d.c` ops `300..=303`
//! (`ap_d_unnest_plan`, `ap_d_pl_cte_pred`, `ap_d_pl_cte_cols`, `ap_d_pl_cte_host`).
#![cfg(feature = "host-pg")]

use crate::hooks::sift_col_eq_pred;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, ap_op, ap_q, ast_op, fd_addr, fd_batch, fd_get, fd_set_batch, list_length, list_op,
    list_ptr, make_node_op, mem_op, read, struct_size, tfn,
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
use crate::ile::safety_pred::agg_cte_query_may_raise;
use crate::ile::safety_pred::agg_cte_query_may_raise_except;
use crate::ile::safety_pred::agg_node_alone;
use crate::ile::safety_pred::agg_node_has_outer_ref;
use crate::ile::safety_pred::agg_node_nonstrict;
use crate::ile::safety_pred::agg_node_quiet;
use crate::ile::safety_pred::agg_op_strategy;
use crate::ile::safety_pred::agg_query_dropped_may_raise;
use crate::ile::safety_pred::agg_query_has_outer_refs;
use crate::ile::safety_pred::agg_unplanned_node_may_raise;
use crate::ile::safety_pred::initplan_of;
use crate::ile::safety_pred::initplan_ok;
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

use crate::plan::host::externs::IndexGetRelation;

fn op_300(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    match sub {
        1 => {
            let p = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                struct_size(SZ_AGGPLAN),
                0,
                0,
            )?;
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
            a.p[0] = u2p(tfn(
                25,
                sift_agg_rel_sources_alloc as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1]), p2u((&mut n as *mut c_int).cast())],
            )?);
            a.i[0] = i64::from(n);
        }
        4 => {
            tfn(91, ptr::null_mut(), &[p2u(a.p[0]), u64::from(a.i[0] != 0)])?;
        }
        5 => {
            tfn(
                108,
                sift_agg_add_join_path as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    p2u(a.p[2]),
                    p2u(a.p[3]),
                    a.d[0].to_bits(),
                    a.d[1].to_bits(),
                    a.d[2].to_bits(),
                ],
            )?;
        }
        6 => {
            let mut att: c_int = 0;
            a.p[0] = u2p(tfn(
                25,
                sift_agg_doc_present_var as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    p2u((&mut att as *mut c_int).cast()),
                ],
            )?);
            a.i[0] = i64::from(att);
        }
        8 => {
            let (mut v, mut k) = (ptr::null::<c_void>(), ptr::null::<c_void>());
            a.u[0] = tfn(
                249,
                sift_agg_json_member as *mut c_void,
                &[
                    p2u(a.p[0]),
                    u64::from(a.i[0] != 0),
                    p2u((&mut v as *mut *const c_void).cast()),
                    p2u((&mut k as *mut *const c_void).cast()),
                ],
            )?;
            a.p[0] = v.cast_mut();
            a.p[1] = k.cast_mut();
        }
        9 => match a.i[0] {
            0 => a.u[0] = u64::from(crate::plan::pb::refuse::arms_noted()),
            1 => {
                tfn(
                    80,
                    sift_agg_arm_refused_rows as *mut c_void,
                    &[p2u(a.p[1]), a.u[1], p2u(a.p[0]), a.d[0].to_bits()],
                )?;
            }
            2 => {
                crate::plan::cte::cols_api::single_refused_rs(p2u(a.p[0]))?;
            }
            _ => {
                tfn(
                    81,
                    sift_agg_refuse as *mut c_void,
                    &[
                        p2u(a.p[0]),
                        a.u[1],
                        p2u(a.p[1]),
                        a.d[0].to_bits(),
                        a.d[1].to_bits(),
                    ],
                )?;
            }
        },
        10 => {
            let [p0, p1] = [p2u(a.p[0]), p2u(a.p[1])];
            if a.i[0] == 15 {
                a.p[0] = u2p(tfn(22, initplan_of as *mut c_void, &[p0, p1])?);
            } else {
                a.u[0] = match a.i[0] {
                    0 => u64::from(crate::ile::safety_pred::node_may_raise_impl(p0 as *mut _)?),
                    1 => tfn(0, agg_node_quiet as *mut c_void, &[p0])?,
                    2 => tfn(0, agg_node_alone as *mut c_void, &[p0])?,
                    3 => u64::from(crate::ile::safety_pred::node_has_extern_param_impl(
                        p0 as *mut _,
                    )?),
                    4 => tfn(
                        262,
                        agg_node_has_outer_ref as *mut c_void,
                        &[p0, a.i[1] as u64],
                    )?,
                    5 => tfn(59, agg_op_strategy as *mut c_void, &[a.u[1], a.u[2]])?,
                    6 => u64::from(crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                        core::ptr::null_mut(),
                    )?),
                    7 => tfn(1, agg_planned_rinfos_may_raise as *mut c_void, &[p0, p1])?,
                    8 => u64::from(crate::ile::safety_pred::planned_virtual_opt_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                        false,
                    )?),
                    9 => u64::from(crate::ile::safety_pred::query_expr_may_raise_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                    )?),
                    10 => u64::from(crate::ile::safety_pred::query_qual_may_raise_impl(
                        p0 as *mut _,
                        p1 as *mut _,
                    )?),
                    11 => tfn(0, agg_query_has_outer_refs as *mut c_void, &[p0])?,
                    12 => tfn(0, agg_query_reads_rls as *mut c_void, &[p0])?,
                    13 => tfn(1, agg_query_rte_has_rls as *mut c_void, &[p0, p1])?,
                    14 => tfn(
                        188,
                        agg_lookup_skip_unsafe as *mut c_void,
                        &[p0, u64::from(a.i[1] != 0), p1],
                    )?,
                    _ => tfn(1, initplan_ok as *mut c_void, &[p0, p1])?,
                };
            }
        }
        11 => match a.i[0] {
            0 => {
                let mut o = ptr::null::<c_void>();
                a.p[0] = u2p(tfn(
                    250,
                    sift_agg_case_count_pred as *mut c_void,
                    &[
                        p2u(a.p[0]),
                        u64::from(a.i[1] != 0),
                        p2u((&mut o as *mut *const c_void).cast()),
                    ],
                )?);
                a.p[1] = o.cast_mut();
            }
            1 => {
                a.u[0] = tfn(
                    262,
                    sift_agg_cells_month_key_ok as *mut c_void,
                    &[p2u(a.p[0]), a.i[1] as u64],
                )?
            }
            2 => {
                a.p[0] = u2p(tfn(
                    21,
                    sift_agg_cells_vqual_dict_var as *mut c_void,
                    &[p2u(a.p[0])],
                )?)
            }
            3 => {
                let mut d = 0.0f64;
                a.u[0] = tfn(
                    1,
                    sift_agg_two_const_double as *mut c_void,
                    &[p2u(a.p[0]), p2u((&mut d as *mut f64).cast())],
                )?;
                a.d[0] = d;
            }
            4 => a.u[0] = tfn(56, sift_agg_const_array_len as *mut c_void, &[p2u(a.p[0])])?,
            5 => {
                a.u[0] = tfn(
                    251,
                    sift_col_eq_pred as *mut c_void,
                    &[a.i[1] as u64, p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2])],
                )?
            }
            6 => a.d[0] = crate::plan::pb::read::sift_agg_fetch_cost(a.i[1] != 0),
            7 => {
                a.d[0] = f64::from_bits(tfn(
                    42,
                    sift_agg_native_read_cost as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1])],
                )?)
            }
            9 => {
                a.p[0] = u2p(tfn(
                    27,
                    sift_agg_rel_card_view as *mut c_void,
                    &[a.u[1], u64::from(a.i[1] != 0)],
                )?)
            }
            10 | 11 => {
                a.u[0] = tfn(
                    258,
                    sift_agg_rel_card_leaf as *mut c_void,
                    &[a.u[1], a.i[1] as u64],
                )?
            }
            _ => return Ok(false),
        },
        12 => {
            let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
            match a.u[1] {
                11 => a.p[0] = u2p(tfn(21, sift_agg_exists_split_values as *mut c_void, &[p0])?),
                12 => {
                    let dm = u2p(p2u(fd_addr(a.p[0], FD_SIFTAGGJOINSHAPE_DIM))
                        + (a.i[0] as u64) * struct_size(SZ_SIFTAGGJOINDIM));
                    a.p[0] = u2p(fd_get(dm, FD_SIFTAGGJOINDIM_ON));
                }
                15 => a.p[0] = u2p(tfn(90, ptr::null_mut(), &[a.u[2], u64::from(a.i[0] != 0)])?),
                17 => a.u[0] = tfn(3, sift_agg_plan_bind as *mut c_void, &[p0, p1, p2])?,
                18 => {
                    a.u[0] = u64::from(crate::plan::rewrites::plan_core::compile_on_impl(
                        p0 as *mut _,
                        p1,
                        p2,
                    )?)
                }
                20 => a.u[0] = tfn(1, sift_agg_plan_fact_ok as *mut c_void, &[p0, p1])?,
                21 => a.u[0] = tfn(1, sift_agg_plan_query_ok as *mut c_void, &[p0, p1])?,
                22 => {
                    a.p[0] = u2p(tfn(
                        22,
                        sift_agg_plan_base_relids as *mut c_void,
                        &[p0, p1],
                    )?)
                }
                23 => a.p[0] = u2p(tfn(21, sift_agg_group_exprs_of as *mut c_void, &[p0])?),
                24 => a.p[0] = crate::ile::host_spec::ext_new_impl()?.cast(),
                25 => a.u[0] = u64::from(plan_column_rs(p0, p1, a.i[0] != 0, p2)?),
                26 => a.u[0] = u64::from(plan_read_column_rs(p0, p1, a.i[0] != 0, p2)?),
                27 => a.u[0] = u64::from(plan_doc_column_rs(p0, p1, p2)?),
                28 => a.u[0] = tfn(3, sift_agg_star_column as *mut c_void, &[p0, p1, p2])?,
                29 => {
                    a.p[0] = u2p(crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
                        p0,
                        p1,
                        a.i[0] != 0,
                        true,
                    )?)
                }
                30 => {
                    a.u[0] = tfn(
                        261,
                        sift_agg_rel_unique_on as *mut c_void,
                        &[p0, a.i[0] as u64, p1],
                    )?
                }
                31 => {
                    a.u[0] = tfn(
                        76,
                        sift_agg_unique_key as *mut c_void,
                        &[a.u[2], a.u[3], a.i[0] as u64, a.i[1] as u64, p0],
                    )?
                }
                32 => a.p[0] = u2p(tfn(22, sift_agg_cte_root as *mut c_void, &[p0, p1])?),
                33 => a.u[0] = tfn(1, sift_agg_is_lateral_arm_case as *mut c_void, &[p0, p1])?,
                34 => {
                    let mut out = ptr::null_mut::<c_void>();
                    a.u[0] = tfn(
                        3,
                        sift_agg_placeholder_values as *mut c_void,
                        &[p0, p1, p2u((&mut out as *mut *mut c_void).cast())],
                    )?;
                    a.p[2] = out;
                }
                35 => a.p[0] = u2p(tfn(21, sift_agg_placeholder_strip as *mut c_void, &[p0])?),
                36 => {
                    a.p[0] = u2p(tfn(
                        22,
                        sift_agg_placeholder_unwrap as *mut c_void,
                        &[p0, p1],
                    )?)
                }
                37 => a.u[0] = tfn(1, sift_agg_placeholder_is_expr as *mut c_void, &[p0, p1])?,
                38 => {
                    a.p[0] = u2p(tfn(
                        23,
                        sift_vn_rewrite_target_opts as *mut c_void,
                        &[p0, 1],
                    )?)
                }
                39 => a.p[0] = u2p(tfn(23, sift_vn_rewrite_aggs_opts as *mut c_void, &[p0, 1])?),
                41 => {
                    a.p[0] = u2p(tfn(
                        22,
                        sift_agg_exists_test_dim_of as *mut c_void,
                        &[p0, p1],
                    )?)
                }
                42 => {
                    a.p[0] = u2p(tfn(
                        22,
                        sift_agg_exists_test_dim_of_sp as *mut c_void,
                        &[p0, p1],
                    )?)
                }
                43 => a.u[0] = tfn(1, sift_agg_exists_filters_late as *mut c_void, &[p0, p1])?,
                44 => {
                    a.p[0] = u2p(tfn(
                        25,
                        sift_agg_guarded_qual as *mut c_void,
                        &[p0, p1, p2],
                    )?)
                }
                45 => {
                    a.p[0] = u2p(tfn(
                        22,
                        sift_agg_strip_safe_json_casts as *mut c_void,
                        &[p0, p1],
                    )?)
                }
                48 => a.u[0] = tfn(0, sift_agg_json_text_unambiguous as *mut c_void, &[p0])?,
                49 => a.u[0] = tfn(3, sift_agg_elems_rte as *mut c_void, &[p0, p1, p2])?,
                50 => {
                    a.u[0] = tfn(
                        225,
                        sift_agg_elems_seed as *mut c_void,
                        &[p0, p1, p2, a.i[0] as u64, p3],
                    )?
                }
                51 => {
                    a.u[0] = tfn(
                        149,
                        sift_agg_table_elems_seed as *mut c_void,
                        &[p0, p1, p2, p3],
                    )?
                }
                52 => a.p[0] = u2p(tfn(21, sift_agg_distinct_tests as *mut c_void, &[p0])?),
                54 => {
                    a.p[0] = u2p(tfn(
                        29,
                        sift_agg_single_rel_query as *mut c_void,
                        &[p0, p1, p2, p3],
                    )?)
                }
                58 => a.u[0] = tfn(5, sift_text_bytes_equal as *mut c_void, &[a.u[2]])?,
                59 => a.u[0] = u64::from(crate::plan::node::datum::type_native(a.u[2] as u32)?),
                _ => a.u[0] = tfn(1, sift_agg_key_generic as *mut c_void, &[p0, p1])?,
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn op_301(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p1, p2, p3, p4, p5] = [
        p2u(a.p[0]),
        p2u(a.p[1]),
        p2u(a.p[2]),
        p2u(a.p[3]),
        p2u(a.p[4]),
    ];
    a.u[0] = match a.u[0] {
        7 => tfn(0, agg_query_sorts_raise as *mut c_void, &[p1])?,
        8 => tfn(0, agg_query_derives_raising as *mut c_void, &[p1])?,
        9 => tfn(1, agg_query_dropped_may_raise as *mut c_void, &[p1, p2])?,
        13 => u64::from(crate::ile::safety_pred::query_one_row_impl(p1 as *mut _)?),
        14 => u64::from(crate::ile::safety_pred::query_has_extern_param_impl(
            p1 as *mut _,
        )?),
        15 => tfn(0, agg_cte_query_may_raise as *mut c_void, &[p1])?,
        16 => tfn(1, agg_cte_query_may_raise_except as *mut c_void, &[p1, p2])?,
        17 => u64::from(crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
            p1 as *mut _,
            p2 as *mut _,
            p3 as *mut _,
            p4 as *mut _,
            a.u[1] != 0,
        )?),
        18 => tfn(0, agg_aggref_raises as *mut c_void, &[p1])?,
        19 => tfn(0, agg_aggref_trans_raises as *mut c_void, &[p1])?,
        20 => u64::from(crate::ile::safety_pred::limit_raises_impl(p1 as *mut _)?),
        21 => tfn(0, agg_rte_raises_itself as *mut c_void, &[p1])?,
        23 => u64::from(crate::ile::safety_pred::has_any_param_impl(p1 as *mut _)?),
        24 => u64::from(crate::ile::safety_pred::node_has_exec_param_impl(
            p1 as *mut _,
        )?),
        25 => tfn(0, agg_unplanned_node_may_raise as *mut c_void, &[p1])?,
        26 => tfn(5, agg_type_user_compared as *mut c_void, &[a.u[1]])?,
        27 => tfn(1, agg_sort_raises as *mut c_void, &[p1, p2])?,
        28 => u64::from(crate::ile::safety_pred::planned_expr_may_raise_impl(
            p1 as *mut _,
            p2 as *mut _,
        )?),
        30 => crate::plan::bridge::ast_helpers::plain_var_impl(p1),
        31 => crate::plan::bridge::ast_helpers::ungroup_expr_impl(p1, p2)?,
        32 => u64::from(crate::plan::bridge::ast_helpers::has_outer_vars_impl(
            p1,
            a.i[0] as i32,
        )?),
        33 => tfn(0, sift_agg_has_jsonb_srf as *mut c_void, &[p1])?,
        34 => tfn(
            3,
            sift_agg_cte_body_exact_bounded as *mut c_void,
            &[p1, p2, p3],
        )?,
        35 => tfn(1, sift_agg_cte_drop_restated as *mut c_void, &[p1, p2])?,
        36 => tfn(1, sift_agg_subplan_is_quiet as *mut c_void, &[p1, p2])?,
        37 => tfn(0, sift_gset_having_safe as *mut c_void, &[p1])?,
        38 => tfn(22, sift_gset_strip_bounded_arith as *mut c_void, &[p1, p2])?,
        39 => tfn(
            26,
            sift_agg_collect_sublinks as *mut c_void,
            &[p1, a.i[0] as u64],
        )?,
        48 => tfn(0, sift_agg_expr_has_jsonb as *mut c_void, &[p1])?,
        49 => u64::from(sift_agg_jsonb_number_cast(a.u[1] as u32)),
        50 => match a.u[1] as u32 {
            21 | 23 | 1082 => 1,
            20 | 1114 | 1184 | 1700 => 2,
            700 | 701 => 3,
            16 => 4,
            25 | 1043 => 5,
            _ => 0,
        },
        51 => tfn(21, sift_agg_placeholder_above_join as *mut c_void, &[p1])?,
        52 => tfn(0, sift_agg_placeholder_below_join as *mut c_void, &[p1])?,
        56 => tfn(0, sift_agg_pgexpr_exec as *mut c_void, &[p1])?,
        57 => tfn(22, sift_agg_elem_reads_as_vars as *mut c_void, &[p1, p2])?,
        58 => tfn(22, sift_agg_tests_split as *mut c_void, &[p1, p2])?,
        59 => tfn(21, sift_agg_rel_leaves as *mut c_void, &[p1])?,
        100 => tfn(247, sift_agg_ptrs_to_list as *mut c_void, &[p1, a.u[1]])?,
        112 => tfn(0, agg_node_nonstrict as *mut c_void, &[p1])?,
        116 => {
            u64::from(crate::plan::node::datum::type_native(a.u[1] as u32)?)
                | (u64::from(type_generic(a.u[1] as u32)?) << 1)
                | (u64::from(sift_dkey_datum_type(a.u[1] as u32)) << 2)
                | (u64::from(genkey_supported(a.u[1] as u32)?) << 3)
        }
        133 => {
            let mut pa = SiftApArgs::default();
            pa.u[0] = 6;
            pa.u[1] = a.u[1];
            pa.i[0] = a.i[0];
            pa.u[2] = a.u[2];
            p2u(make_node_op(&mut pa)?)
        }
        138 => crate::plan::bridge::pg_ops::make_rtr(a.u[1] as u32)?,
        139 => crate::plan::bridge::ast_helpers::case_when_impl(p1, p2)?,
        140 => tfn(
            29,
            sift_agg_single_rel_query as *mut c_void,
            &[p1, 0, p2, p3],
        )?,
        141 => tfn(21, sift_agg_quiet_param as *mut c_void, &[p1])?,
        148 => tfn(
            27,
            sift_store_ops_for_oid as *mut c_void,
            &[a.u[1], u64::from(a.u[2] != 0)],
        )?,
        162 => tfn(22, sift_cte_resolve_values_rtes as *mut c_void, &[p1, p2])?,
        163 => {
            tfn(
                72,
                sift_agg_add_nulling_relids as *mut c_void,
                &[p1, a.u[1], p2],
            )?;
            0
        }
        164 => {
            tfn(
                35,
                sift_agg_strip_checked_jsonb_srfs as *mut c_void,
                &[p1, p2, p3, p4, p5],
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

fn op_302(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p, co, e] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2])];
    a.u[0] = match a.u[0] {
        1 => u64::from(
            tfn(3, sift_agg_star_column as *mut c_void, &[p, e, co])? != 0
                || tfn(3, sift_agg_unnest_column as *mut c_void, &[p, e, co])? != 0,
        ),
        3 => tfn(
            4,
            sift_agg_star_joined_col as *mut c_void,
            &[p, e, u64::from(a.u[1] != 0), co],
        )?,
        8 => {
            let mut path = ptr::null_mut::<c_void>();
            let dc = tfn(
                22,
                sift_agg_doc_chain as *mut c_void,
                &[e, p2u((&mut path as *mut *mut c_void).cast())],
            )?;
            a.u[1] = p2u(path);
            dc
        }
        9 => {
            let mut at: c_int = 0;
            tfn(
                25,
                sift_agg_doc_present_var as *mut c_void,
                &[p, e, p2u((&mut at as *mut c_int).cast())],
            )?
        }
        10 => tfn(3, sift_agg_unnest_column as *mut c_void, &[p, e, co])?,
        12 => tfn(58, sift_agg_unnest_test_vatt as *mut c_void, &[p, e])?,
        _ => return Ok(false),
    };
    Ok(true)
}

fn op_303(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match a.u[0] {
        0 => {
            let cs = a.p[0];
            let mut oa = SiftApArgs::default();
            oa.u[0] = 16;
            oa.u[1] = 2;
            oa.p[0] = cs;
            let has_spec = ap_q(11, &mut oa) != 0;
            let mut o2 = SiftApArgs::default();
            o2.u[0] = 16;
            o2.u[1] = 1;
            o2.p[0] = cs;
            let is_sc = ap_q(11, &mut o2) != 0;
            let cp = u2p(fd_get(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE));
            let mut oids = ptr::null_mut::<c_void>();
            if has_spec {
                let sp = crate::ile::host_spec::spec_unpack_impl(cp, core::ptr::null_mut())?.cast();
                let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
                if rid != 0 {
                    let h = tfn(265, IndexGetRelation as *mut c_void, &[rid, 0])?;
                    oids = list_op(2, oids, ptr::null_mut(), 0, h)?.p[0];
                }
                let [ext, rt] = fd_batch(sp, [FD_SIFTAGGSPEC_EXT, FD_SIFTAGGSPEC_ROUTE]);
                if ext != 0 {
                    let _ = mem_op(3, u2p(ext), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                }
                if rt != 0 {
                    tfn(31, sift_agg_scope_route_free as *mut c_void, &[rt])?;
                }
                let _ = mem_op(3, sp, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            } else if is_sc && !cp.is_null() {
                let scs = u2p(list_ptr(cp, 0));
                for i in 0..list_length(scs) as i64 {
                    let us = u2p(tfn(
                        21,
                        sift_agg_scope_spec_unpack as *mut c_void,
                        &[list_ptr(scs, i)],
                    )?);
                    let rid = fd_get(us, FD_SCOPESPEC_RELID);
                    if rid != 0 {
                        let h = tfn(265, IndexGetRelation as *mut c_void, &[rid, 0])?;
                        oids = list_op(2, oids, ptr::null_mut(), 0, h)?.p[0];
                    }
                }
            }
            a.p[0] = oids;
        }
        17 => {
            let p = a.p[0];
            if a.u[1] == 1 {
                let [rt, rl, wa] =
                    fd_batch(p, [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL, FD_AGGPLAN_WHY_AT]);
                let relid_i = read::relopt_relid(rl);
                let mut ra = SiftApArgs::default();
                ra.u[0] = 3;
                ra.p[0] = u2p(rt);
                ra.u[1] = relid_i;
                ap_op(201, &mut ra)?;
                let rid = fd_get(ra.p[0], FD_RANGETBLENTRY_RELID);
                let mut ex = ptr::null_mut::<c_void>();
                tfn(
                    3,
                    sift_agg_placeholder_values as *mut c_void,
                    &[p2u(p), wa, p2u((&mut ex as *mut *mut c_void).cast())],
                )?;
                ast_op(28, ex, ptr::null_mut(), ptr::null_mut(), relid_i, 1, 0, 0)?;
                let mut dp = SiftApArgs::default();
                dp.u[0] = 19;
                dp.p[0] = ex;
                dp.u[1] = rid;
                ap_op(201, &mut dp)?;
                a.p[0] = dp.p[0];
            } else {
                let [why, rl] = fd_batch(p, [FD_AGGPLAN_WHY, FD_AGGPLAN_REL]);
                let tup = fd_get(u2p(rl), FD_RELOPTINFO_TUPLES);
                tfn(
                    80,
                    sift_agg_arm_refused_rows as *mut c_void,
                    &[p2u(c"single".as_ptr().cast()), why, p2u(a.p[1]), tup],
                )?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        300 => op_300(a),
        301 => op_301(a),
        302 => op_302(a),
        303 => op_303(a),
        _ => Ok(false),
    }
}
