#![cfg(feature = "host-pg")]
use super::u2p;
use crate::hooks::sift_col_eq_pred;
use crate::hooks::{
    sift_agg_placeholder_is_expr, sift_dkey_datum_type, sift_store_ops_for_oid,
    sift_text_bytes_equal,
};
use crate::ile::call_raises_ops::agg_type_user_compared;
use crate::ile::exists_split::{
    sift_agg_exists_filters_late, sift_agg_exists_split_values, sift_agg_exists_test_dim_of,
    sift_agg_exists_test_dim_of_sp,
};
use crate::ile::host_spec;
use crate::ile::jsonb::{
    sift_agg_has_jsonb_srf, sift_agg_quiet_param, sift_agg_strip_safe_json_casts,
};
use crate::ile::jsonb_exact::sift_agg_cte_body_exact_bounded;
use crate::ile::keys_src::{sift_agg_plan_bind, sift_agg_rel_sources_alloc};
use crate::ile::safety::{
    agg_aggref_raises, agg_aggref_trans_raises, agg_planned_rinfos_may_raise,
};
use crate::ile::unique_key::{sift_agg_rel_unique_on, sift_agg_unique_key};
use crate::ile::util::sift_agg_rel_card_view;
use crate::plan::bridge::ast_helpers::sift_agg_single_rel_query;
use crate::plan::bridge::shells_spill::{sift_agg_elems_rte, sift_agg_elems_seed};
use crate::plan::cte::cols_api::{plan_column_rs, plan_doc_column_rs, plan_read_column_rs};
use crate::plan::expr::coalesce::sift_agg_jsonb_number_cast;
use crate::plan::fuse::exec_safety::{agg_lookup_skip_unsafe, sift_agg_subplan_is_quiet};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{fd_addr, fd_get, list_length, list_ptr, read, struct_size};
use crate::plan::host::externs::IndexGetRelation;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::extern_param;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::node::datum::{sift_agg_key_generic, type_generic};
use crate::plan::pb::exports::card::{
    sift_agg_native_read_cost, sift_cte_resolve_values_rtes, sift_gset_having_safe,
    sift_gset_strip_bounded_arith,
};
use crate::plan::pb::exports::join::{sift_agg_scope_spec_unpack, sift_agg_tests_split};
use crate::plan::pb::exports::{
    sift_agg_arm_refused_rows, sift_agg_const_array_len, sift_agg_group_exprs_of,
    sift_agg_plan_base_relids, sift_agg_plan_fact_ok, sift_agg_plan_query_ok, sift_agg_refuse,
};
use crate::plan::pb::refuse;
use crate::plan::qual::exports::{
    sift_agg_doc_chain, sift_agg_json_member, sift_agg_json_text_unambiguous,
};
use crate::plan::qual::filter::{sift_agg_doc_present_var, sift_agg_guarded_qual};
use crate::plan::qual::scan_bounds::{
    sift_agg_cells_month_key_ok, sift_agg_cells_vqual_dict_var, sift_agg_table_elems_seed,
    sift_agg_two_const_double,
};
use crate::plan::rewrites::plan::sift_agg_add_join_path;
use crate::plan::s1::exports::{
    sift_agg_case_count_pred, sift_agg_pgexpr_exec, sift_vn_rewrite_aggs_opts,
    sift_vn_rewrite_target_opts,
};
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::plan::{sift_agg_star_column, sift_agg_star_joined_col};
use crate::plan::tail::key_push::sift_agg_distinct_tests;
use crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case;
use crate::plan::tail::placeholder::sift_agg_cte_drop_restated;
use crate::plan::tail::rows_out::{sift_agg_placeholder_above_join, sift_agg_placeholder_values};
use crate::plan::unnest::elements::sift_agg_elem_reads_as_vars;
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_vatt;
use crate::plan::unnest::jsonb_seed::sift_agg_unnest_column;
use core::ffi::{c_int, c_void};
use core::ptr;
use safety_pred::{
    agg_node_alone, agg_node_quiet, agg_op_strategy, agg_query_dropped_may_raise,
    agg_query_has_outer_refs, agg_unplanned_node_may_raise, initplan_of, initplan_ok,
};
use sift_abi::PgNode;
use sift_host::SiftError;
pub fn unnest_plan(a: &mut crate::plan::host::operations::ApUnnestPlan) -> Result<bool, SiftError> {
    let sub = a.action;
    match sub {
        1 => {
            let p = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
            fd_set_ptr(p, FD_AGGPLAN_ROOT, a.root);
            fd_set_ptr(p, FD_AGGPLAN_REL, a.relation);
            fd_set_ptr(p, FD_AGGPLAN_PG_INPUT, a.input);
            fd_set_ptr(p, FD_AGGPLAN_OUT, a.output);
            a.root = p.cast();
        }
        2 | 6 => {
            let mut result: c_int = 0;
            let (left, right, out) = (a.root, a.relation, (&raw mut result).cast::<c_void>());
            let f = if sub == 2 {
                sift_agg_rel_sources_alloc as *mut PgNode
            } else {
                sift_agg_doc_present_var as *mut PgNode
            };
            a.root = invoke::ptr_ptr_ptr_ptr(f, left.cast(), right.cast(), out.cast())?.cast();
            a.kind = i64::from(result);
        }
        4 => {
            invoke::source_close(a.root.cast(), u64::from(a.kind != 0))?;
        }
        5 => {
            invoke::void_ptr_ptr_ptr_ptr_f64_f64_f64(
                sift_agg_add_join_path as *mut PgNode,
                a.root.cast(),
                a.relation.cast(),
                a.input.cast(),
                a.output.cast(),
                a.rows.to_bits(),
                a.startup.to_bits(),
                a.total.to_bits(),
            )?;
        }
        8 => {
            let (mut v, mut k) = (ptr::null::<PgNode>(), ptr::null::<PgNode>());
            a.action = invoke::bool_ptr_bool_ptr_ptr(
                sift_agg_json_member as *mut PgNode,
                a.root.cast(),
                u64::from(a.kind != 0),
                (&raw mut v).cast(),
                (&raw mut k).cast(),
            )?;
            a.root = v.cast_mut().cast();
            a.relation = k.cast_mut().cast();
        }
        9 => match a.kind {
            0 => a.action = u64::from(refuse::arms_noted()),
            1 => {
                invoke::void_ptr_u32_ptr_f64(
                    sift_agg_arm_refused_rows as *mut PgNode,
                    a.relation.cast(),
                    a.expression,
                    a.root.cast(),
                    a.rows.to_bits(),
                )?;
            }
            2 => {
                crate::plan::cte::cols_api::single_refused_rs(a.root.cast())?;
            }
            _ => {
                invoke::void_ptr_u32_ptr_f64_f64(
                    sift_agg_refuse as *mut PgNode,
                    a.root.cast(),
                    a.expression,
                    a.relation.cast(),
                    a.rows.to_bits(),
                    a.startup.to_bits(),
                )?;
            }
        },
        10 => {
            let [p0, p1] = [
                a.root.cast::<sift_abi::HostPlannerInfo>(),
                a.relation.cast::<sift_abi::HostPlannerInfo>(),
            ];
            if a.kind == 15 {
                a.root =
                    (invoke::ptr_ptr_ptr(initplan_of as *mut PgNode, p0.cast(), p1.cast())?).cast();
            } else {
                a.action = match a.kind {
                    0 => u64::from(safety_pred::node_may_raise_impl(
                        p0.cast::<c_void>().cast(),
                    )?),
                    1 => invoke::bool_ptr(agg_node_quiet as *mut PgNode, p0.cast())?,
                    2 => invoke::bool_ptr(agg_node_alone as *mut PgNode, p0.cast())?,
                    3 => u64::from(safety_pred::node_has_extern_param_impl(
                        p0.cast::<c_void>().cast_const().cast(),
                    )?),
                    4 => u64::from(safety_pred::outer_refs_node_impl(
                        p0.cast::<c_void>().cast_const().cast(),
                        a.attribute as c_int,
                    )?),
                    5 => invoke::int_u32_u32(
                        agg_op_strategy as *mut PgNode,
                        a.expression,
                        a.type_id,
                    )?,
                    6 => u64::from(safety_pred::planned_expr_may_raise_after_impl(
                        p0,
                        p1.cast::<c_void>().cast(),
                        ptr::null_mut(),
                    )?),
                    7 => invoke::bool_ptr_ptr(
                        agg_planned_rinfos_may_raise as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?,
                    8 => u64::from(safety_pred::planned_virtual_opt_impl(
                        p0,
                        p1.cast::<c_void>().cast(),
                        false,
                    )?),
                    9 => u64::from(safety_pred::query_expr_may_raise_impl(
                        p0.cast::<c_void>().cast(),
                        p1.cast::<c_void>().cast(),
                    )?),
                    10 => u64::from(safety_pred::query_qual_may_raise_impl(
                        p0.cast::<c_void>().cast(),
                        p1.cast::<c_void>().cast(),
                    )?),
                    11 => invoke::bool_ptr(agg_query_has_outer_refs as *mut PgNode, p0.cast())?,
                    12 => u64::from(crate::ile::safety::query_reads_rls_impl(
                        p0.cast::<c_void>().cast_const().cast(),
                    )?),
                    13 => u64::from(crate::ile::safety::rte_has_rls_impl(
                        p0.cast::<c_void>().cast_const().cast(),
                        p1.cast::<c_void>().cast_const().cast(),
                        false,
                    )?),
                    14 => invoke::bool_ptr_bool_ptr(
                        agg_lookup_skip_unsafe as *mut PgNode,
                        p0.cast(),
                        u64::from(a.attribute != 0),
                        p1.cast(),
                    )?,
                    _ => invoke::bool_ptr_ptr(initplan_ok as *mut PgNode, p0.cast(), p1.cast())?,
                };
            }
        }
        11 => match a.kind {
            0 => {
                let mut o = ptr::null::<PgNode>();
                a.root = (invoke::ptr_ptr_bool_ptr(
                    sift_agg_case_count_pred as *mut PgNode,
                    a.root.cast(),
                    u64::from(a.attribute != 0),
                    (&raw mut o).cast(),
                )?)
                .cast();
                a.relation = o.cast_mut().cast();
            }
            1 => {
                a.action = invoke::bool_ptr_int(
                    sift_agg_cells_month_key_ok as *mut PgNode,
                    a.root.cast(),
                    a.attribute as u64,
                )?
            }
            2 => {
                a.root =
                    (invoke::ptr_ptr(sift_agg_cells_vqual_dict_var as *mut PgNode, a.root.cast())?)
                        .cast()
            }
            3 => {
                let mut d = 0.0f64;
                a.action = invoke::bool_ptr_ptr(
                    sift_agg_two_const_double as *mut PgNode,
                    a.root.cast(),
                    (&raw mut d).cast(),
                )?;
                a.rows = d;
            }
            4 => {
                a.action = invoke::int_ptr(sift_agg_const_array_len as *mut PgNode, a.root.cast())?
            }
            5 => {
                a.action = invoke::bool_int_ptr_ptr_ptr(
                    sift_col_eq_pred as *mut PgNode,
                    a.attribute as u64,
                    a.root.cast(),
                    a.relation.cast(),
                    a.input.cast(),
                )?
            }
            6 => a.rows = crate::plan::pb::read::sift_agg_fetch_cost(a.attribute != 0),
            7 => {
                a.rows = f64::from_bits(invoke::f64_ptr_ptr(
                    sift_agg_native_read_cost as *mut PgNode,
                    a.root.cast(),
                    a.relation.cast(),
                )?)
            }
            9 => {
                a.root = (invoke::ptr_u32_bool(
                    sift_agg_rel_card_view as *mut PgNode,
                    a.expression,
                    u64::from(a.attribute != 0),
                )?)
                .cast()
            }
            10 | 11 => {
                a.action = i64::from(crate::ile::util::rel_card_leaf_impl(
                    a.expression as u32,
                    a.attribute as i32,
                )?) as u64
            }
            _ => return Ok(false),
        },
        12 => {
            let [p0, p1, p2, p3] = [a.root, a.relation.cast(), a.input.cast(), a.output.cast()];
            let pair = |target| {
                invoke::ptr_ptr_ptr(target, p0.cast(), p1.cast()).map(|p| p.cast::<c_void>())
            };
            match a.expression {
                11 => {
                    a.root =
                        (invoke::ptr_ptr(sift_agg_exists_split_values as *mut PgNode, p0.cast())?)
                            .cast()
                }
                12 => {
                    let dm = fd_addr(a.root.cast(), FD_SIFTAGGJOINSHAPE_DIM).wrapping_byte_add(
                        ((a.kind as u64) * struct_size(SZ_SIFTAGGJOINDIM)) as usize,
                    );
                    a.root = field_pointer(dm.cast_const().cast(), FD_SIFTAGGJOINDIM_ON);
                }
                15 => a.root = u2p(invoke::source_open(a.type_id, u64::from(a.kind != 0))?).cast(),
                17 => {
                    a.action = invoke::bool_ptr_ptr_ptr(
                        sift_agg_plan_bind as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                    )?
                }
                18 => {
                    a.action = u64::from(crate::plan::rewrites::plan::compile_on_impl(
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                    )?)
                }
                op @ (20 | 21) => {
                    let f = if op == 20 {
                        sift_agg_plan_fact_ok as *mut PgNode
                    } else {
                        sift_agg_plan_query_ok as *mut PgNode
                    };
                    a.action = invoke::bool_ptr_ptr(f, p0.cast(), p1.cast())?;
                }
                22 => {
                    a.root = invoke::ptr_ptr_ptr(
                        sift_agg_plan_base_relids as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?
                    .cast()
                }
                23 => {
                    a.root =
                        invoke::ptr_ptr(sift_agg_group_exprs_of as *mut PgNode, p0.cast())?.cast()
                }
                24 => a.root = host_spec::ext_new_impl()?.cast(),
                op @ (25 | 26) => {
                    let f = if op == 25 {
                        plan_column_rs
                    } else {
                        plan_read_column_rs
                    };
                    a.action = u64::from(f(p0.cast(), p1.cast(), a.kind != 0, p2.cast())?);
                }
                27 => {
                    a.action = u64::from(plan_doc_column_rs(
                        p0.cast(),
                        (p1) as usize as u64,
                        p2.cast(),
                    )?)
                }
                28 => {
                    a.action = invoke::bool_ptr_ptr_ptr(
                        sift_agg_star_column as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                    )?
                }
                29 => {
                    a.root = (u2p(crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
                        p0.cast(),
                        (p1) as usize as u64,
                        a.kind != 0,
                        true,
                    )?))
                    .cast()
                }
                30 => {
                    a.action = invoke::bool_ptr_int_ptr(
                        sift_agg_rel_unique_on as *mut PgNode,
                        p0.cast(),
                        a.kind as u64,
                        p1.cast(),
                    )?
                }
                31 => {
                    a.action = invoke::bool_u32_u32_int_int_ptr(
                        sift_agg_unique_key as *mut PgNode,
                        a.type_id,
                        a.flags,
                        a.kind as u64,
                        a.attribute as u64,
                        p0.cast(),
                    )?
                }
                33 => {
                    a.action = invoke::bool_ptr_ptr(
                        sift_agg_is_lateral_arm_case as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?
                }
                34 => {
                    let mut out = ptr::null_mut::<PgNode>();
                    a.action = invoke::bool_ptr_ptr_ptr(
                        sift_agg_placeholder_values as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        (&raw mut out).cast(),
                    )?;
                    a.input = out.cast();
                }
                35 => {
                    a.root = u2p(crate::plan::tail::rows_out::below_join_strip_mut(
                        p0.cast(),
                    )?)
                    .cast()
                }
                36 => {
                    a.root =
                        crate::plan::tail::rows_out::placeholder_unwrap_impl(p0.cast(), p1.cast())?
                            .cast()
                }
                37 => {
                    a.action = invoke::bool_ptr_ptr(
                        sift_agg_placeholder_is_expr as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?
                }
                op @ (38 | 39) => {
                    let f = if op == 38 {
                        sift_vn_rewrite_target_opts as *mut PgNode
                    } else {
                        sift_vn_rewrite_aggs_opts as *mut PgNode
                    };
                    a.root = invoke::ptr_ptr_bool(f, p0.cast(), 1)?.cast();
                }
                41 => a.root = (pair(sift_agg_exists_test_dim_of as *mut _)?).cast(),
                42 => a.root = (pair(sift_agg_exists_test_dim_of_sp as *mut _)?).cast(),
                43 => {
                    a.action = invoke::bool_ptr_ptr(
                        sift_agg_exists_filters_late as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?
                }
                44 => {
                    a.root = invoke::ptr_ptr_ptr_ptr(
                        sift_agg_guarded_qual as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                    )?
                    .cast()
                }
                45 => a.root = (pair(sift_agg_strip_safe_json_casts as *mut _)?).cast(),
                48 => {
                    a.action =
                        invoke::bool_ptr(sift_agg_json_text_unambiguous as *mut PgNode, p0.cast())?
                }
                49 => {
                    a.action = invoke::bool_ptr_ptr_ptr(
                        sift_agg_elems_rte as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                    )?
                }
                50 => {
                    a.action = invoke::bool_ptr_ptr_ptr_int_ptr(
                        sift_agg_elems_seed as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        a.kind as u64,
                        p3.cast(),
                    )?
                }
                51 => {
                    a.action = invoke::bool_ptr_ptr_ptr_ptr(
                        sift_agg_table_elems_seed as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        p3.cast(),
                    )?
                }
                52 => {
                    a.root =
                        (invoke::ptr_ptr(sift_agg_distinct_tests as *mut PgNode, p0.cast())?).cast()
                }
                54 => {
                    a.root = (invoke::ptr_ptr_ptr_ptr_ptr(
                        sift_agg_single_rel_query as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        p3.cast(),
                    )?)
                    .cast()
                }
                58 => a.action = invoke::bool_u32(sift_text_bytes_equal as *mut PgNode, a.type_id)?,
                59 => {
                    a.action = u64::from(crate::plan::node::datum::type_native(a.type_id as u32)?)
                }
                60 => {
                    a.action = invoke::bool_ptr_ptr(
                        sift_agg_key_generic as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?
                }
                action => {
                    return Err(SiftError::invariant(format!(
                        "sift planner: no action {action}"
                    )));
                }
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
pub(crate) mod checks;
pub fn cte_columns(a: &mut crate::plan::host::operations::ApCteColumns) -> Result<bool, SiftError> {
    let [p, co, e] = [a.plan, a.column, a.expression.cast()];
    a.kind = match a.kind {
        1 => u64::from(
            invoke::bool_ptr_ptr_ptr(
                sift_agg_star_column as *mut PgNode,
                p.cast(),
                e.cast(),
                co.cast(),
            )? != 0
                || invoke::bool_ptr_ptr_ptr(
                    sift_agg_unnest_column as *mut PgNode,
                    p.cast(),
                    e.cast(),
                    co.cast(),
                )? != 0,
        ),
        3 => invoke::bool_ptr_ptr_bool_ptr(
            sift_agg_star_joined_col as *mut PgNode,
            p.cast(),
            e.cast(),
            u64::from(a.numeric_paths != 0),
            co.cast(),
        )?,
        8 => {
            let mut path = ptr::null_mut::<PgNode>();
            let dc = invoke::ptr_ptr_ptr(
                sift_agg_doc_chain as *mut PgNode,
                e.cast(),
                (&raw mut path).cast(),
            )?;
            a.numeric_paths = (path) as usize as u64;
            (dc) as usize as u64
        }
        9 => {
            let mut at: c_int = 0;
            (invoke::ptr_ptr_ptr_ptr(
                sift_agg_doc_present_var as *mut PgNode,
                p.cast(),
                e.cast(),
                (&raw mut at).cast(),
            )?) as usize as u64
        }
        10 => invoke::bool_ptr_ptr_ptr(
            sift_agg_unnest_column as *mut PgNode,
            p.cast(),
            e.cast(),
            co.cast(),
        )?,
        12 => invoke::int_ptr_ptr(sift_agg_unnest_test_vatt as *mut PgNode, p.cast(), e.cast())?,
        _ => return Ok(false),
    };
    Ok(true)
}
pub fn cte_host(a: &mut crate::plan::host::operations::ApCteHost) -> Result<bool, SiftError> {
    match a.action {
        0 => {
            let cs = a.plan;
            let has_spec = ((inspect::method_flags(cs.cast_const().cast()) >> 2) & 1) != 0;
            let is_sc = ((inspect::method_flags(cs.cast_const().cast()) >> 1) & 1) != 0;
            let cp = field_pointer(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE);
            let mut oids = ptr::null_mut::<PgNode>();
            if has_spec {
                let sp = host_spec::spec_unpack_impl(cp.cast(), ptr::null_mut::<PgNode>())?.cast();
                let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
                if rid != 0 {
                    let h = invoke::u32_u32_bool(IndexGetRelation as *mut PgNode, rid, 0)?;
                    oids = pg::append_oid(oids.cast(), h)?.cast();
                }
                super::summary::free_spec(sp)?;
            } else if is_sc && !cp.is_null() {
                let scs = list_node(cp.cast(), 0);
                for i in 0..list_length(scs.cast()) as i64 {
                    let us = invoke::ptr_ptr(
                        sift_agg_scope_spec_unpack as *mut PgNode,
                        list_ptr(scs.cast(), i).cast(),
                    )?;
                    let rid = fd_get(us, FD_SCOPESPEC_RELID);
                    if rid != 0 {
                        let h = invoke::u32_u32_bool(IndexGetRelation as *mut PgNode, rid, 0)?;
                        oids = pg::append_oid(oids.cast(), h)?.cast();
                    }
                }
            }
            a.plan = oids.cast();
        }
        17 => {
            let p = a.plan;
            if a.mode == 1 {
                let rt = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_ROOT);
                let rl = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_REL);
                let wa = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_WHY_AT);
                let relid_i = read::relopt_relid(rl);
                let ra = pg::planner_rte(rt.cast(), relid_i)?;
                let rid = fd_get(ra.cast_const().cast(), FD_RANGETBLENTRY_RELID);
                let mut ex = ptr::null_mut::<PgNode>();
                invoke::bool_ptr_ptr_ptr(
                    sift_agg_placeholder_values as *mut PgNode,
                    p.cast(),
                    wa,
                    (&raw mut ex).cast(),
                )?;
                pg::ast_change_vars(ex.cast(), relid_i, 1, 0)?;
                let dp = pg::deparse(ex.cast(), rid, 0, 0)?;
                a.plan = dp.cast();
            } else {
                let why = fd_get(p.cast_const().cast(), FD_AGGPLAN_WHY);
                let rl = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_REL);
                let tup = fd_get(rl, FD_RELOPTINFO_TUPLES);
                invoke::void_ptr_u32_ptr_f64(
                    sift_agg_arm_refused_rows as *mut PgNode,
                    c"single".as_ptr().cast_mut().cast(),
                    why,
                    a.input.cast(),
                    tup,
                )?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
use crate::ile::safety_pred;
