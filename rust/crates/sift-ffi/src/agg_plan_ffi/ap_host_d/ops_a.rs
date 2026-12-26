//! Rust handlers for slimmed `agg_plan_pg_d.c` ops `300..=303`
//! (`ap_d_unnest_plan`, `ap_d_pl_cte_pred`, `ap_d_pl_cte_cols`, `ap_d_pl_cte_host`).
#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, ast_op, fd_addr, fd_batch, fd_get, fd_set_batch, list_op, list_q,
    make_node_op, mem_op, struct_size, tfn,
};

use crate::agg_core::exec::distinct_key::sift_dkey_datum_type;
use crate::agg_core::plan::pb::exports::sift_agg_arm_refused_rows;
use crate::agg_core::plan::pb::exports::sift_agg_const_array_len;
use crate::agg_core::plan::pb::exports::sift_agg_cte_root;
use crate::agg_core::plan::pb::exports::sift_agg_group_exprs_of;
use crate::agg_core::plan::pb::exports::sift_agg_native_read_cost;
use crate::agg_core::plan::pb::exports::sift_agg_plan_base_relids;
use crate::agg_core::plan::pb::exports::sift_agg_plan_fact_ok;
use crate::agg_core::plan::pb::exports::sift_agg_plan_query_ok;
use crate::agg_core::plan::pb::exports::sift_agg_refuse;
use crate::agg_core::plan::pb::exports::sift_agg_scope_spec_unpack;
use crate::agg_core::plan::pb::exports::sift_agg_tests_split;
use crate::agg_core::plan::pb::exports::sift_cte_resolve_values_rtes;
use crate::agg_core::plan::pb::exports::sift_gset_having_safe;
use crate::agg_core::plan::pb::exports::sift_gset_strip_bounded_arith;
use crate::agg_core::plan::pb::read::sift_agg_fetch_cost;
use crate::agg_core::plan::pb::refuse::sift_agg_arms_noted;
use crate::agg_core::plan::pg_qual_bounds::sift_agg_cells_month_key_ok;
use crate::agg_core::plan::pg_qual_bounds::sift_agg_cells_vqual_dict_var;
use crate::agg_core::plan::pg_qual_bounds::sift_agg_table_elems_seed;
use crate::agg_core::plan::pg_qual_bounds::sift_agg_two_const_double;
use crate::agg_core::plan::pg_shells_spill::sift_agg_elems_rte;
use crate::agg_core::plan::pg_shells_spill::sift_agg_elems_seed;
use crate::agg_core::plan::qual_exports::sift_agg_doc_chain;
use crate::agg_core::plan::qual_exports::sift_agg_expr_has_jsonb;
use crate::agg_core::plan::qual_exports::sift_agg_json_member;
use crate::agg_core::plan::qual_exports::sift_agg_json_text_unambiguous;
use crate::agg_core::plan::qual_exports::sift_agg_rel_leaves;
use crate::agg_core::plan::star_plan::sift_agg_star_column;
use crate::agg_core::plan::star_plan::sift_agg_star_joined_col;
use crate::agg_core_b_ffi::shells::sift_text_bytes_equal;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_add_nulling_relids;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_case_when;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_collect_sublinks;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_has_outer_vars;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_plain_var;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_ptrs_to_list;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_single_rel_query;
use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_ungroup_expr;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_add_join_path;
use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_compile_on;
use crate::agg_plan_pl_rest_ffi::qual_filter::sift_agg_doc_present_var;
use crate::agg_plan_pl_rest_ffi::qual_filter::sift_agg_guarded_qual;
use crate::agg_plan_pl_rest_ffi::tail_a::sift_agg_distinct_tests;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_above_join;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_below_join;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_strip;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_unwrap;
use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_values;
use crate::agg_plan_pl_rest_ffi::tail_c::sift_agg_cte_drop_restated;
use crate::agg_plan_pl_rest_ffi::tail_e_lu::sift_agg_is_lateral_arm_case;
use crate::ile::call_raises::agg_rte_raises_itself;
use crate::ile::call_raises_ops::agg_query_derives_raising;
use crate::ile::call_raises_ops::agg_type_user_compared;
use crate::ile::exists_split::sift_agg_exists_filters_late;
use crate::ile::exists_split::sift_agg_exists_split_values;
use crate::ile::exists_split::sift_agg_exists_test_dim_of;
use crate::ile::exists_split::sift_agg_exists_test_dim_of_sp;
use crate::ile::host_spec::sift_agg_ext_new;
use crate::ile::host_spec::sift_agg_spec_unpack;
use crate::ile::jsonb::sift_agg_has_jsonb_srf;
use crate::ile::jsonb::sift_agg_quiet_param;
use crate::ile::jsonb::sift_agg_strip_checked_jsonb_srfs;
use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
use crate::ile::jsonb_exact::sift_agg_cte_body_exact_bounded;
use crate::ile::keys_src::sift_agg_plan_bind;
use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::ile::keys_src::sift_agg_rel_sources_alloc;
use crate::ile::safety::agg_aggref_raises;
use crate::ile::safety::agg_aggref_trans_raises;
use crate::ile::safety::agg_planned_qual_may_raise;
use crate::ile::safety::agg_planned_rinfos_may_raise;
use crate::ile::safety::agg_query_reads_rls;
use crate::ile::safety::agg_query_rte_has_rls;
use crate::ile::safety::agg_query_sorts_raise;
use crate::ile::safety::agg_relid_has_rls;
use crate::ile::safety::agg_sort_raises;
use crate::ile::safety_pred::agg_cte_body_expr_may_raise_stack;
use crate::ile::safety_pred::agg_cte_query_may_raise;
use crate::ile::safety_pred::agg_cte_query_may_raise_except;
use crate::ile::safety_pred::agg_limit_raises;
use crate::ile::safety_pred::agg_node_alone;
use crate::ile::safety_pred::agg_node_has_exec_param;
use crate::ile::safety_pred::agg_node_has_extern_param;
use crate::ile::safety_pred::agg_node_has_outer_ref;
use crate::ile::safety_pred::agg_node_has_param;
use crate::ile::safety_pred::agg_node_may_raise;
use crate::ile::safety_pred::agg_node_nonstrict;
use crate::ile::safety_pred::agg_node_quiet;
use crate::ile::safety_pred::agg_op_strategy;
use crate::ile::safety_pred::agg_planned_expr_may_raise;
use crate::ile::safety_pred::agg_planned_virtual_expr_may_raise;
use crate::ile::safety_pred::agg_query_dropped_may_raise;
use crate::ile::safety_pred::agg_query_expr_may_raise;
use crate::ile::safety_pred::agg_query_has_extern_param;
use crate::ile::safety_pred::agg_query_has_outer_refs;
use crate::ile::safety_pred::agg_query_one_row;
use crate::ile::safety_pred::agg_query_qual_may_raise;
use crate::ile::safety_pred::agg_unplanned_node_may_raise;
use crate::ile::safety_pred::initplan_of;
use crate::ile::safety_pred::initplan_ok;
use crate::ile::unique_key::sift_agg_rel_unique_on;
use crate::ile::unique_key::sift_agg_unique_key;
use crate::ile::util::sift_agg_rel_card_leaf;
use crate::ile::util::sift_agg_rel_card_view;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_column;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_doc_column;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_json_test;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_read_column;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_single_refused;
use crate::r3_ajsp_ffi::scope_route::sift_agg_scope_route_free;
use crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic;
use crate::r3_apv_ffi::core_a::datum::sift_agg_type_generic;
use crate::r3_apv_ffi::core_a::datum::sift_agg_type_native;
use crate::r3_apv_ffi::core_a::fuse_safety::agg_lookup_skip_unsafe;
use crate::r3_apv_ffi::core_a::fuse_safety::sift_agg_subplan_is_quiet;
use crate::r3_apv_ffi::core_a::ht_pg::sift_genkey_supported;
use crate::r3_apv_ffi::expr_coal_cache::sift_agg_jsonb_number_cast;
use crate::r3_apv_ffi::s1_exports::sift_agg_case_count_pred;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_exec;
use crate::r3_apv_ffi::s1_exports::sift_vn_rewrite_aggs_opts;
use crate::r3_apv_ffi::s1_exports::sift_vn_rewrite_target_opts;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::shm::agg_join::exports::sift_agg_placeholder_is_expr;
use crate::unnest_pg::exists_plan::sift_agg_unnest_test_vatt;
use crate::unnest_pg::jsonb_seed::sift_agg_unnest_column;
use crate::unnest_pg::unnest_a::sift_agg_elem_reads_as_vars;

use crate::agg_plan_ffi::ap_pg_externs::IndexGetRelation;

unsafe extern "C" {
    fn sift_col_eq_pred(leaf: c_int, eq: *const c_void, p: *mut c_void, v: *mut c_void) -> bool;
}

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
            0 => a.u[0] = tfn(68, sift_agg_arms_noted as *mut c_void, &[])?,
            1 => {
                tfn(
                    80,
                    sift_agg_arm_refused_rows as *mut c_void,
                    &[p2u(a.p[1]), a.u[1], p2u(a.p[0]), a.d[0].to_bits()],
                )?;
            }
            2 => {
                tfn(31, sift_agg_single_refused as *mut c_void, &[p2u(a.p[0])])?;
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
                    0 => tfn(0, agg_node_may_raise as *mut c_void, &[p0])?,
                    1 => tfn(0, agg_node_quiet as *mut c_void, &[p0])?,
                    2 => tfn(0, agg_node_alone as *mut c_void, &[p0])?,
                    3 => tfn(0, agg_node_has_extern_param as *mut c_void, &[p0])?,
                    4 => tfn(
                        262,
                        agg_node_has_outer_ref as *mut c_void,
                        &[p0, a.i[1] as u64],
                    )?,
                    5 => tfn(59, agg_op_strategy as *mut c_void, &[a.u[1], a.u[2]])?,
                    6 => tfn(1, agg_planned_qual_may_raise as *mut c_void, &[p0, p1])?,
                    7 => tfn(1, agg_planned_rinfos_may_raise as *mut c_void, &[p0, p1])?,
                    8 => tfn(
                        1,
                        agg_planned_virtual_expr_may_raise as *mut c_void,
                        &[p0, p1],
                    )?,
                    9 => tfn(1, agg_query_expr_may_raise as *mut c_void, &[p0, p1])?,
                    10 => tfn(1, agg_query_qual_may_raise as *mut c_void, &[p0, p1])?,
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
            6 => {
                a.d[0] = f64::from_bits(tfn(
                    51,
                    sift_agg_fetch_cost as *mut c_void,
                    &[u64::from(a.i[1] != 0)],
                )?)
            }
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
                18 => a.u[0] = tfn(3, sift_agg_compile_on as *mut c_void, &[p0, p1, p2])?,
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
                24 => a.p[0] = u2p(tfn(69, sift_agg_ext_new as *mut c_void, &[])?),
                25 => {
                    a.u[0] = tfn(
                        4,
                        sift_agg_plan_column as *mut c_void,
                        &[p0, p1, u64::from(a.i[0] != 0), p2],
                    )?
                }
                26 => {
                    a.u[0] = tfn(
                        4,
                        sift_agg_plan_read_column as *mut c_void,
                        &[p0, p1, u64::from(a.i[0] != 0), p2],
                    )?
                }
                27 => a.u[0] = tfn(3, sift_agg_plan_doc_column as *mut c_void, &[p0, p1, p2])?,
                28 => a.u[0] = tfn(3, sift_agg_star_column as *mut c_void, &[p0, p1, p2])?,
                29 => {
                    a.p[0] = u2p(tfn(
                        24,
                        sift_agg_plan_json_test as *mut c_void,
                        &[p0, p1, u64::from(a.i[0] != 0)],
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
                59 => a.u[0] = tfn(5, sift_agg_type_native as *mut c_void, &[a.u[2]])?,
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
        13 => tfn(0, agg_query_one_row as *mut c_void, &[p1])?,
        14 => tfn(0, agg_query_has_extern_param as *mut c_void, &[p1])?,
        15 => tfn(0, agg_cte_query_may_raise as *mut c_void, &[p1])?,
        16 => tfn(1, agg_cte_query_may_raise_except as *mut c_void, &[p1, p2])?,
        17 => tfn(
            14,
            agg_cte_body_expr_may_raise_stack as *mut c_void,
            &[p1, p2, p3, p4, u64::from(a.u[1] != 0)],
        )?,
        18 => tfn(0, agg_aggref_raises as *mut c_void, &[p1])?,
        19 => tfn(0, agg_aggref_trans_raises as *mut c_void, &[p1])?,
        20 => tfn(0, agg_limit_raises as *mut c_void, &[p1])?,
        21 => tfn(0, agg_rte_raises_itself as *mut c_void, &[p1])?,
        23 => tfn(0, agg_node_has_param as *mut c_void, &[p1])?,
        24 => tfn(0, agg_node_has_exec_param as *mut c_void, &[p1])?,
        25 => tfn(0, agg_unplanned_node_may_raise as *mut c_void, &[p1])?,
        26 => tfn(5, agg_type_user_compared as *mut c_void, &[a.u[1]])?,
        27 => tfn(1, agg_sort_raises as *mut c_void, &[p1, p2])?,
        28 => tfn(1, agg_planned_expr_may_raise as *mut c_void, &[p1, p2])?,
        30 => tfn(21, sift_agg_plain_var as *mut c_void, &[p1])?,
        31 => tfn(22, sift_agg_ungroup_expr as *mut c_void, &[p1, p2])?,
        32 => tfn(
            262,
            sift_agg_has_outer_vars as *mut c_void,
            &[p1, a.i[0] as u64],
        )?,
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
        49 => tfn(5, sift_agg_jsonb_number_cast as *mut c_void, &[a.u[1]])?,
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
            tfn(5, sift_agg_type_native as *mut c_void, &[a.u[1]])?
                | (tfn(5, sift_agg_type_generic as *mut c_void, &[a.u[1]])? << 1)
                | (tfn(5, sift_dkey_datum_type as *mut c_void, &[a.u[1]])? << 2)
                | (tfn(5, sift_genkey_supported as *mut c_void, &[a.u[1]])? << 3)
        }
        133 => {
            let mut pa = SiftApArgs::default();
            pa.u[0] = 6;
            pa.u[1] = a.u[1];
            pa.i[0] = a.i[0];
            pa.u[2] = a.u[2];
            p2u(make_node_op(&mut pa)?)
        }
        138 => {
            let mut ra = SiftApArgs::default();
            ra.u[0] = 0;
            ra.u[1] = 32; // RangeTblRef
            let r = make_node_op(&mut ra)?;
            crate::agg_plan_ffi::ap_host::fd_set(r, FD_RANGETBLREF_RTINDEX, a.u[1]);
            p2u(r)
        }
        139 => tfn(22, sift_agg_case_when as *mut c_void, &[p1, p2])?,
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
            tfn(5, sift_agg_rel_scannable as *mut c_void, &[a.u[1]])?
                | (tfn(5, agg_relid_has_rls as *mut c_void, &[a.u[1]])? << 1)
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
                let sp = u2p(tfn(22, sift_agg_spec_unpack as *mut c_void, &[p2u(cp), 0])?);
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
                let scs = u2p(list_q(1, cp, 0, ptr::null_mut(), 0));
                for i in 0..list_q(0, scs, 0, ptr::null_mut(), 0) as i64 {
                    let us = u2p(tfn(
                        21,
                        sift_agg_scope_spec_unpack as *mut c_void,
                        &[list_q(1, scs, i, ptr::null_mut(), 0)],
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
                let relid_i = fd_get(u2p(rl), FD_RELOPTINFO_RELID);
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

pub(super) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        300 => op_300(a),
        301 => op_301(a),
        302 => op_302(a),
        303 => op_303(a),
        _ => Ok(false),
    }
}
