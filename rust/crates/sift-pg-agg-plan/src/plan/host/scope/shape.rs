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
use crate::ile::safety::{agg_aggref_raises, agg_aggref_trans_raises};
use crate::ile::unique_key::{sift_agg_rel_unique_on, sift_agg_unique_key};
use crate::plan::bridge::ast_helpers::sift_agg_single_rel_query;
use crate::plan::bridge::shells_spill::{sift_agg_elems_rte, sift_agg_elems_seed};
use crate::plan::cte::cols_api::{plan_column_rs, plan_doc_column_rs, plan_read_column_rs};
use crate::plan::expr::coalesce::sift_agg_jsonb_number_cast;
use crate::plan::fuse::exec_safety::{agg_lookup_skip_unsafe, sift_agg_subplan_is_quiet};
use crate::plan::host::client::{fd_addr, fd_get, list_length, list_ptr, read, struct_size};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::externs::IndexGetRelation;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::extern_param;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::node::datum::{sift_agg_key_generic, type_generic};
use crate::plan::pb::exports::card::{
    sift_cte_resolve_values_rtes, sift_gset_having_safe, sift_gset_strip_bounded_arith,
};
use crate::plan::pb::exports::join::{sift_agg_scope_spec_unpack, sift_agg_tests_split};
use crate::plan::pb::exports::{
    sift_agg_arm_refused_rows, sift_agg_const_array_len, sift_agg_plan_query_ok, sift_agg_refuse,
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
    agg_query_dropped_may_raise, agg_query_has_outer_refs, agg_unplanned_node_may_raise,
};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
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
            crate::plan::rewrites::plan_paths::add_join_path_impl(
                a.root.cast(),
                a.relation.cast(),
                a.input.cast(),
                a.output.cast(),
                a.rows,
                a.startup,
                a.total,
            )?;
        }
        8 => {
            let (mut v, mut k) = (ptr::null::<PgNode>(), ptr::null::<PgNode>());
            a.action = unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_json_member(
                        a.root.cast(),
                        a.kind != 0,
                        (&raw mut v).cast(),
                        (&raw mut k).cast(),
                    ))
                })
            }?;
            a.root = v.cast_mut().cast();
            a.relation = k.cast_mut().cast();
        }
        9 => match a.kind {
            0 => a.action = u64::from(refuse::arms_noted()),
            1 => {
                unsafe {
                    sift_agg_arm_refused_rows(
                        a.relation.cast(),
                        (a.expression) as u32,
                        a.root.cast(),
                        a.rows,
                    )
                }?;
            }
            2 => {
                crate::plan::cte::cols_api::single_refused_rs(a.root.cast())?;
            }
            _ => {
                unsafe {
                    pg_try_call(|| {
                        sift_agg_refuse(
                            a.root.cast(),
                            (a.expression) as u32,
                            a.relation.cast(),
                            a.rows,
                            a.startup,
                        );
                    })
                }?;
            }
        },
        10 => {
            let [p0, p1] = [
                a.root.cast::<sift_abi::HostPlannerInfo>(),
                a.relation.cast::<sift_abi::HostPlannerInfo>(),
            ];
            if a.kind == 15 {
                a.root = crate::ile::safety::initplan_of_impl(p0, p1.cast())?.cast();
            } else {
                a.action = match a.kind {
                    0 => u64::from(safety_pred::node_may_raise_impl(p0.cast())?),
                    1 => u64::from(safety_pred::node_quiet_impl(p0.cast())?),
                    2 => u64::from(safety_pred::node_alone_impl(p0.cast())?),
                    3 => u64::from(safety_pred::node_has_extern_param_impl(
                        p0.cast_const().cast(),
                    )?),
                    4 => u64::from(safety_pred::outer_refs_node_impl(
                        p0.cast_const().cast(),
                        a.attribute as c_int,
                    )?),
                    5 => i64::from(safety_pred::op_strategy_impl(
                        a.expression as u32,
                        a.type_id as u32,
                    )?) as u64,
                    6 => u64::from(safety_pred::planned_expr_may_raise_after_impl(
                        p0,
                        p1.cast(),
                        ptr::null_mut(),
                    )?),
                    7 => u64::from(crate::ile::safety::planned_rinfos_may_raise_impl(
                        p0,
                        p1.cast(),
                    )?),
                    8 => u64::from(safety_pred::planned_virtual_opt_impl(p0, p1.cast(), false)?),
                    9 => u64::from(safety_pred::query_expr_may_raise_impl(
                        p0.cast(),
                        p1.cast(),
                    )?),
                    10 => u64::from(safety_pred::query_qual_may_raise_impl(
                        p0.cast(),
                        p1.cast(),
                    )?),
                    11 => {
                        unsafe { pg_try_call(|| u64::from(agg_query_has_outer_refs(p0.cast()))) }?
                    }
                    12 => u64::from(crate::ile::safety::query_reads_rls_impl(
                        p0.cast_const().cast(),
                    )?),
                    13 => u64::from(crate::ile::safety::rte_has_rls_impl(
                        p0.cast_const().cast(),
                        p1.cast_const().cast(),
                        false,
                    )?),
                    14 => unsafe {
                        pg_try_call(|| {
                            u64::from(agg_lookup_skip_unsafe(
                                p0.cast(),
                                a.attribute != 0,
                                p1.cast(),
                            ))
                        })
                    }?,
                    _ => u64::from(safety_pred::initplan_ok_impl(p0, p1.cast())?),
                };
            }
        }
        11 => match a.kind {
            0 => {
                let mut o = ptr::null::<PgNode>();
                a.root = (crate::plan::host::invoke::ptr_ptr_bool_ptr(
                    sift_agg_case_count_pred as *mut PgNode,
                    a.root.cast(),
                    u64::from(a.attribute != 0),
                    (&raw mut o).cast(),
                )?)
                .cast();
                a.relation = o.cast_mut().cast();
            }
            1 => {
                a.action = crate::plan::host::invoke::bool_ptr_int(
                    sift_agg_cells_month_key_ok as *mut PgNode,
                    a.root.cast(),
                    a.attribute as u64,
                )?
            }
            2 => {
                a.root = (unsafe {
                    pg_try_call(|| {
                        sift_agg_cells_vqual_dict_var(a.root.cast())
                            .cast_mut()
                            .cast::<sift_abi::PgNode>()
                    })
                }?)
                .cast()
            }
            3 => {
                let mut d = 0.0f64;
                a.action = crate::plan::host::invoke::bool_ptr_ptr(
                    sift_agg_two_const_double as *mut PgNode,
                    a.root.cast(),
                    (&raw mut d).cast(),
                )?;
                a.rows = d;
            }
            4 => {
                a.action = unsafe {
                    pg_try_call(|| (sift_agg_const_array_len(a.root.cast())) as i64 as u64)
                }?
            }
            5 => {
                a.action = crate::plan::host::invoke::bool_int_ptr_ptr_ptr(
                    sift_col_eq_pred as *mut sift_abi::PgNode,
                    a.attribute as u64,
                    a.root.cast(),
                    a.relation.cast(),
                    a.input.cast(),
                )?
            }
            6 => a.rows = crate::plan::pb::read::sift_agg_fetch_cost(a.attribute != 0),
            7 => {
                a.rows =
                    crate::plan::pb::read::native_read_cost_rs(a.root.cast(), a.relation.cast())?
            }
            9 => {
                a.root =
                    crate::ile::util::rel_card_view_impl(a.expression as u32, a.attribute != 0)?
                        .cast_mut()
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
                    a.root = (unsafe { sift_agg_exists_split_values((p0).cast_const().cast()) }
                        .map(|p| p.cast::<sift_abi::PgNode>())?)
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
                    a.action = unsafe {
                        sift_agg_plan_bind(p0.cast(), (p1).cast_const().cast(), p2.cast())
                    }
                    .map(u64::from)?
                }
                18 => {
                    a.action = u64::from(crate::plan::rewrites::plan::compile_on_impl(
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                    )?)
                }
                20 => {
                    a.action = u64::from(crate::plan::pb::core::plan_fact_ok_rs(
                        p0.cast(),
                        p1.cast(),
                    )?);
                }
                21 => {
                    a.action = u64::from(unsafe { sift_agg_plan_query_ok(p0.cast(), p1.cast()) }?);
                }
                22 => {
                    a.root =
                        crate::plan::pb::core::plan_base_relids_rs(p0.cast(), p1.cast())?.cast()
                }
                23 => a.root = crate::plan::pb::core::group_exprs_of_rs(p0.cast())?.cast(),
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
                    a.action = unsafe {
                        pg_try_call(|| {
                            u64::from(sift_agg_star_column(p0.cast(), p1.cast(), p2.cast()))
                        })
                    }?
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
                    a.action = unsafe {
                        sift_agg_rel_unique_on(
                            (p0).cast_const().cast(),
                            (a.kind as u64) as i32,
                            (p1).cast_const().cast(),
                        )
                    }
                    .map(u64::from)?
                }
                31 => {
                    let (ty, fl, kd, att) = (
                        a.type_id as u32,
                        a.flags as u32,
                        a.kind as i32,
                        a.attribute as i32,
                    );
                    a.action = unsafe {
                        pg_try_call(|| u64::from(sift_agg_unique_key(ty, fl, kd, att, p0.cast())))
                    }?;
                }
                33 => {
                    a.action = crate::plan::host::invoke::bool_ptr_ptr(
                        sift_agg_is_lateral_arm_case as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                    )?
                }
                34 => {
                    let mut out = ptr::null_mut::<PgNode>();
                    a.action = crate::plan::host::invoke::bool_ptr_ptr_ptr(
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
                    a.action = unsafe {
                        pg_try_call(|| {
                            u64::from(sift_agg_placeholder_is_expr(p0.cast(), p1.cast()))
                        })
                    }?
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
                    a.action =
                        unsafe { sift_agg_exists_filters_late((p0).cast_const().cast(), p1.cast()) }
                            .map(u64::from)?
                }
                44 => {
                    a.root = unsafe {
                        pg_try_call(|| {
                            (sift_agg_guarded_qual(p0.cast(), p1.cast(), p2.cast()))
                                .cast::<sift_abi::PgNode>()
                        })
                    }?
                    .cast()
                }
                45 => a.root = (pair(sift_agg_strip_safe_json_casts as *mut _)?).cast(),
                48 => {
                    a.action = unsafe {
                        pg_try_call(|| u64::from(sift_agg_json_text_unambiguous(p0.cast())))
                    }?
                }
                49 => {
                    a.action = unsafe {
                        pg_try_call(|| {
                            u64::from(sift_agg_elems_rte(p0.cast(), p1.cast(), p2.cast()))
                        })
                    }?
                }
                50 => {
                    let k = a.kind as i32;
                    a.action = unsafe {
                        pg_try_call(|| {
                            u64::from(sift_agg_elems_seed(
                                p0.cast(),
                                p1.cast(),
                                p2.cast(),
                                k,
                                p3.cast(),
                            ))
                        })
                    }?;
                }
                51 => {
                    a.action = crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr(
                        sift_agg_table_elems_seed as *mut PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        p3.cast(),
                    )?
                }
                52 => {
                    a.root = (crate::plan::host::invoke::ptr_ptr(
                        sift_agg_distinct_tests as *mut PgNode,
                        p0.cast(),
                    )?)
                    .cast()
                }
                54 => {
                    a.root = (unsafe {
                        pg_try_call(|| {
                            (sift_agg_single_rel_query(p0.cast(), p1.cast(), p2.cast(), p3.cast()))
                                .cast::<sift_abi::PgNode>()
                        })
                    }?)
                    .cast()
                }
                58 => {
                    a.action = unsafe {
                        pg_try_call(|| u64::from(sift_text_bytes_equal((a.type_id) as u32)))
                    }?
                }
                59 => {
                    a.action = u64::from(crate::plan::node::datum::type_native(a.type_id as u32)?)
                }
                60 => {
                    a.action = unsafe {
                        pg_try_call(|| u64::from(sift_agg_key_generic(p0.cast(), p1.cast())))
                    }?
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
            unsafe {
                pg_try_call(|| u64::from(sift_agg_star_column(p.cast(), e.cast(), co.cast())))
            }? != 0
                || unsafe {
                    pg_try_call(|| u64::from(sift_agg_unnest_column(p.cast(), e.cast(), co.cast())))
                }? != 0,
        ),
        3 => crate::plan::host::invoke::bool_ptr_ptr_bool_ptr(
            sift_agg_star_joined_col as *mut PgNode,
            p.cast(),
            e.cast(),
            u64::from(a.numeric_paths != 0),
            co.cast(),
        )?,
        8 => {
            let mut path = ptr::null_mut::<PgNode>();
            let dc = unsafe {
                pg_try_call(|| {
                    (sift_agg_doc_chain(e.cast(), (&raw mut path).cast()))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            a.numeric_paths = (path) as usize as u64;
            (dc) as usize as u64
        }
        9 => {
            let mut at: c_int = 0;
            (unsafe {
                pg_try_call(|| {
                    (sift_agg_doc_present_var(p.cast(), e.cast(), (&raw mut at).cast()))
                        .cast::<sift_abi::PgNode>()
                })
            }?) as usize as u64
        }
        10 => unsafe {
            pg_try_call(|| u64::from(sift_agg_unnest_column(p.cast(), e.cast(), co.cast())))
        }?,
        12 => crate::plan::host::invoke::int_ptr_ptr(
            sift_agg_unnest_test_vatt as *mut PgNode,
            p.cast(),
            e.cast(),
        )?,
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
                    let h =
                        unsafe { pg_try_call(|| (IndexGetRelation((rid) as u32, false)) as u64) }?;
                    oids = pg::append_oid(oids.cast(), h)?.cast();
                }
                super::summary::free_spec(sp)?;
            } else if is_sc && !cp.is_null() {
                let scs = list_node(cp.cast(), 0);
                for i in 0..list_length(scs.cast()) as i64 {
                    let us = unsafe {
                        pg_try_call(|| {
                            (sift_agg_scope_spec_unpack(list_ptr(scs.cast(), i).cast()))
                                .cast::<sift_abi::PgNode>()
                        })
                    }?;
                    let rid = fd_get(us, FD_SCOPESPEC_RELID);
                    if rid != 0 {
                        let h = unsafe {
                            pg_try_call(|| (IndexGetRelation((rid) as u32, false)) as u64)
                        }?;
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
                crate::plan::host::invoke::bool_ptr_ptr_ptr(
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
                unsafe {
                    sift_agg_arm_refused_rows(
                        (c"single".as_ptr().cast_mut()).cast(),
                        (why) as u32,
                        a.input.cast(),
                        f64::from_bits(tup),
                    )
                }?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
use crate::ile::safety_pred;
