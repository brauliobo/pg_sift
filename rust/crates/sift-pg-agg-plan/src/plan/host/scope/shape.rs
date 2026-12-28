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
use crate::ile::unique_key::sift_agg_unique_key;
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
use crate::plan::host::client::{
    SiftApArgs, fd_addr, fd_get, list_length, list_ptr, read, struct_size,
};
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
    sift_agg_arm_refused_rows, sift_agg_const_array_len, sift_agg_refuse,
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
    agg_unplanned_node_may_raise, initplan_of, initplan_ok,
};
use sift_host::SiftError;
pub fn unnest_plan(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    match sub {
        1 => {
            let p = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
            fd_set_ptr(p, FD_AGGPLAN_ROOT, a.p[0]);
            fd_set_ptr(p, FD_AGGPLAN_REL, a.p[1]);
            fd_set_ptr(p, FD_AGGPLAN_PG_INPUT, a.p[2]);
            fd_set_ptr(p, FD_AGGPLAN_OUT, a.p[3]);
            a.p[0] = p;
        }
        2 | 6 => {
            let mut result: c_int = 0;
            let (left, right, out) = (a.p[0], a.p[1], (&raw mut result).cast::<c_void>());
            a.p[0] = if sub == 2 {
                invoke::ptr_ptr_ptr_ptr(
                    sift_agg_rel_sources_alloc as *mut c_void,
                    left,
                    right,
                    out,
                )?
            } else {
                invoke::ptr_ptr_ptr_ptr(sift_agg_doc_present_var as *mut c_void, left, right, out)?
            };
            a.i[0] = i64::from(result);
        }
        4 => {
            invoke::source_close(a.p[0], u64::from(a.i[0] != 0))?;
        }
        5 => {
            invoke::void_ptr_ptr_ptr_ptr_f64_f64_f64(
                sift_agg_add_join_path as *mut c_void,
                a.p[0],
                a.p[1],
                a.p[2],
                a.p[3],
                a.d[0].to_bits(),
                a.d[1].to_bits(),
                a.d[2].to_bits(),
            )?;
        }
        8 => {
            let (mut v, mut k) = (ptr::null::<c_void>(), ptr::null::<c_void>());
            a.u[0] = invoke::bool_ptr_bool_ptr_ptr(
                sift_agg_json_member as *mut c_void,
                a.p[0],
                u64::from(a.i[0] != 0),
                (&raw mut v).cast(),
                (&raw mut k).cast(),
            )?;
            a.p[0] = v.cast_mut();
            a.p[1] = k.cast_mut();
        }
        9 => match a.i[0] {
            0 => a.u[0] = u64::from(refuse::arms_noted()),
            1 => {
                invoke::void_ptr_u32_ptr_f64(
                    sift_agg_arm_refused_rows as *mut c_void,
                    a.p[1],
                    a.u[1],
                    a.p[0],
                    a.d[0].to_bits(),
                )?;
            }
            2 => {
                crate::plan::cte::cols_api::single_refused_rs(a.p[0])?;
            }
            _ => {
                invoke::void_ptr_u32_ptr_f64_f64(
                    sift_agg_refuse as *mut c_void,
                    a.p[0],
                    a.u[1],
                    a.p[1],
                    a.d[0].to_bits(),
                    a.d[1].to_bits(),
                )?;
            }
        },
        10 => {
            let [p0, p1] = [
                a.p[0].cast::<sift_abi::HostPlannerInfo>(),
                a.p[1].cast::<sift_abi::HostPlannerInfo>(),
            ];
            if a.i[0] == 15 {
                a.p[0] = invoke::ptr_ptr_ptr(initplan_of as *mut c_void, p0.cast(), p1.cast())?;
            } else {
                a.u[0] = match a.i[0] {
                    0 => u64::from(safety_pred::node_may_raise_impl(p0.cast::<c_void>())?),
                    1 => invoke::bool_ptr(agg_node_quiet as *mut c_void, p0.cast())?,
                    2 => invoke::bool_ptr(agg_node_alone as *mut c_void, p0.cast())?,
                    3 => u64::from(safety_pred::node_has_extern_param_impl(
                        p0.cast::<c_void>(),
                    )?),
                    4 => u64::from(safety_pred::outer_refs_node_impl(
                        p0.cast::<c_void>(),
                        a.i[1] as i32,
                    )?),
                    5 => invoke::int_u32_u32(agg_op_strategy as *mut c_void, a.u[1], a.u[2])?,
                    6 => u64::from(safety_pred::planned_expr_may_raise_after_impl(
                        p0,
                        p1.cast::<c_void>(),
                        ptr::null_mut(),
                    )?),
                    7 => u64::from(crate::ile::safety::planned_rinfos_may_raise_impl(
                        p0,
                        p1.cast(),
                    )?),
                    8 => u64::from(safety_pred::planned_virtual_opt_impl(
                        p0,
                        p1.cast::<c_void>(),
                        false,
                    )?),
                    9 => u64::from(safety_pred::query_expr_may_raise_impl(
                        p0.cast::<c_void>(),
                        p1.cast::<c_void>(),
                    )?),
                    10 => u64::from(safety_pred::query_qual_may_raise_impl(
                        p0.cast::<c_void>(),
                        p1.cast::<c_void>(),
                    )?),
                    11 => u64::from(crate::ile::safety_pred::outer_refs_impl(
                        ptr::null_mut(),
                        0,
                        p0.cast(),
                        true,
                    )?),
                    12 => u64::from(crate::ile::safety::query_reads_rls_impl(
                        p0.cast::<c_void>(),
                    )?),
                    13 => u64::from(crate::ile::safety::rte_has_rls_impl(
                        p0.cast::<c_void>(),
                        p1.cast::<c_void>(),
                        false,
                    )?),
                    14 => invoke::bool_ptr_bool_ptr(
                        agg_lookup_skip_unsafe as *mut c_void,
                        p0.cast(),
                        u64::from(a.i[1] != 0),
                        p1.cast(),
                    )?,
                    _ => invoke::bool_ptr_ptr(initplan_ok as *mut c_void, p0.cast(), p1.cast())?,
                };
            }
        }
        11 => match a.i[0] {
            0 => {
                let mut o = ptr::null::<c_void>();
                a.p[0] = invoke::ptr_ptr_bool_ptr(
                    sift_agg_case_count_pred as *mut c_void,
                    a.p[0],
                    u64::from(a.i[1] != 0),
                    (&raw mut o).cast(),
                )?;
                a.p[1] = o.cast_mut();
            }
            1 => {
                a.u[0] = invoke::bool_ptr_int(
                    sift_agg_cells_month_key_ok as *mut c_void,
                    a.p[0],
                    a.i[1] as u64,
                )?
            }
            2 => a.p[0] = invoke::ptr_ptr(sift_agg_cells_vqual_dict_var as *mut c_void, a.p[0])?,
            3 => {
                let mut d = 0.0f64;
                a.u[0] = invoke::bool_ptr_ptr(
                    sift_agg_two_const_double as *mut c_void,
                    a.p[0],
                    (&raw mut d).cast(),
                )?;
                a.d[0] = d;
            }
            4 => a.u[0] = invoke::int_ptr(sift_agg_const_array_len as *mut c_void, a.p[0])?,
            5 => {
                a.u[0] = invoke::bool_int_ptr_ptr_ptr(
                    sift_col_eq_pred as *mut c_void,
                    a.i[1] as u64,
                    a.p[0],
                    a.p[1],
                    a.p[2],
                )?
            }
            6 => a.d[0] = crate::plan::pb::read::sift_agg_fetch_cost(a.i[1] != 0),
            7 => {
                a.d[0] = f64::from_bits(invoke::f64_ptr_ptr(
                    sift_agg_native_read_cost as *mut c_void,
                    a.p[0],
                    a.p[1],
                )?)
            }
            9 => {
                a.p[0] = invoke::ptr_u32_bool(
                    sift_agg_rel_card_view as *mut c_void,
                    a.u[1],
                    u64::from(a.i[1] != 0),
                )?
            }
            10 | 11 => {
                a.u[0] = i64::from(crate::ile::util::rel_card_leaf_impl(
                    a.u[1] as u32,
                    a.i[1] as i32,
                )?) as u64
            }
            _ => return Ok(false),
        },
        12 => {
            let [p0, p1, p2, p3] = [a.p[0], a.p[1], a.p[2], a.p[3]];
            let pair = |target| invoke::ptr_ptr_ptr(target, p0, p1).map(|p| p.cast::<c_void>());
            match a.u[1] {
                11 => a.p[0] = invoke::ptr_ptr(sift_agg_exists_split_values as *mut c_void, p0)?,
                12 => {
                    let dm = fd_addr(a.p[0], FD_SIFTAGGJOINSHAPE_DIM).wrapping_byte_add(
                        ((a.i[0] as u64) * struct_size(SZ_SIFTAGGJOINDIM)) as usize,
                    );
                    a.p[0] = field_pointer(dm, FD_SIFTAGGJOINDIM_ON);
                }
                15 => a.p[0] = u2p(invoke::source_open(a.u[2], u64::from(a.i[0] != 0))?),
                17 => {
                    a.u[0] =
                        invoke::bool_ptr_ptr_ptr(sift_agg_plan_bind as *mut c_void, p0, p1, p2)?
                }
                18 => {
                    a.u[0] = u64::from(crate::plan::rewrites::plan::compile_on_impl(
                        p0.cast(),
                        p1,
                        p2,
                    )?)
                }
                20 => {
                    a.u[0] = u64::from(crate::plan::pb::core::plan_fact_ok_rs(
                        p0.cast(),
                        p1.cast(),
                    )?)
                }
                21 => {
                    a.u[0] = u64::from(crate::plan::pb::core::plan_query_ok_rs(
                        p0.cast(),
                        p1.cast(),
                    )?)
                }
                22 => a.p[0] = crate::plan::pb::core::plan_base_relids_rs(p0.cast(), p1.cast())?,
                23 => a.p[0] = crate::plan::pb::core::group_exprs_of_rs(p0.cast())?,
                24 => a.p[0] = host_spec::ext_new_impl()?.cast(),
                25 => a.u[0] = u64::from(plan_column_rs(p0, p1, a.i[0] != 0, p2)?),
                26 => a.u[0] = u64::from(plan_read_column_rs(p0, p1, a.i[0] != 0, p2)?),
                27 => a.u[0] = u64::from(plan_doc_column_rs(p0, (p1) as usize as u64, p2)?),
                28 => {
                    a.u[0] =
                        invoke::bool_ptr_ptr_ptr(sift_agg_star_column as *mut c_void, p0, p1, p2)?
                }
                29 => {
                    a.p[0] = u2p(crate::plan::cte::cols_api::plan_json_vars_or_test_rs(
                        p0,
                        (p1) as usize as u64,
                        a.i[0] != 0,
                        true,
                    )?)
                }
                30 => {
                    let n = a.i[0].max(0) as usize;
                    let ks = if p1.is_null() || n == 0 {
                        &[]
                    } else {
                        // SAFETY: `p1` points to `n` live `CSiftAggKey` entries.
                        unsafe { core::slice::from_raw_parts(p1.cast(), n) }
                    };
                    a.u[0] = u64::from(crate::ile::unique_key::rel_unique_on_impl(p0, ks)?);
                }
                31 => {
                    a.u[0] = invoke::bool_u32_u32_int_int_ptr(
                        sift_agg_unique_key as *mut c_void,
                        a.u[2],
                        a.u[3],
                        a.i[0] as u64,
                        a.i[1] as u64,
                        p0,
                    )?
                }
                33 => {
                    a.u[0] =
                        invoke::bool_ptr_ptr(sift_agg_is_lateral_arm_case as *mut c_void, p0, p1)?
                }
                34 => {
                    let mut out = ptr::null_mut::<c_void>();
                    a.u[0] = invoke::bool_ptr_ptr_ptr(
                        sift_agg_placeholder_values as *mut c_void,
                        p0,
                        p1,
                        (&raw mut out).cast(),
                    )?;
                    a.p[2] = out;
                }
                35 => a.p[0] = u2p(crate::plan::tail::rows_out::below_join_strip_mut(p0)?),
                36 => a.p[0] = crate::plan::tail::rows_out::placeholder_unwrap_impl(p0, p1)?,
                37 => {
                    a.u[0] =
                        invoke::bool_ptr_ptr(sift_agg_placeholder_is_expr as *mut c_void, p0, p1)?
                }
                38 => {
                    a.p[0] =
                        invoke::ptr_ptr_bool(sift_vn_rewrite_target_opts as *mut c_void, p0, 1)?
                }
                39 => {
                    a.p[0] = invoke::ptr_ptr_bool(sift_vn_rewrite_aggs_opts as *mut c_void, p0, 1)?
                }
                41 => a.p[0] = pair(sift_agg_exists_test_dim_of as *mut _)?,
                42 => a.p[0] = pair(sift_agg_exists_test_dim_of_sp as *mut _)?,
                43 => {
                    a.u[0] =
                        invoke::bool_ptr_ptr(sift_agg_exists_filters_late as *mut c_void, p0, p1)?
                }
                44 => {
                    a.p[0] =
                        invoke::ptr_ptr_ptr_ptr(sift_agg_guarded_qual as *mut c_void, p0, p1, p2)?
                }
                45 => a.p[0] = pair(sift_agg_strip_safe_json_casts as *mut _)?,
                48 => a.u[0] = invoke::bool_ptr(sift_agg_json_text_unambiguous as *mut c_void, p0)?,
                49 => {
                    a.u[0] =
                        invoke::bool_ptr_ptr_ptr(sift_agg_elems_rte as *mut c_void, p0, p1, p2)?
                }
                50 => {
                    a.u[0] = invoke::bool_ptr_ptr_ptr_int_ptr(
                        sift_agg_elems_seed as *mut c_void,
                        p0,
                        p1,
                        p2,
                        a.i[0] as u64,
                        p3,
                    )?
                }
                51 => {
                    a.u[0] = invoke::bool_ptr_ptr_ptr_ptr(
                        sift_agg_table_elems_seed as *mut c_void,
                        p0,
                        p1,
                        p2,
                        p3,
                    )?
                }
                52 => a.p[0] = invoke::ptr_ptr(sift_agg_distinct_tests as *mut c_void, p0)?,
                54 => {
                    a.p[0] = invoke::ptr_ptr_ptr_ptr_ptr(
                        sift_agg_single_rel_query as *mut c_void,
                        p0,
                        p1,
                        p2,
                        p3,
                    )?
                }
                58 => a.u[0] = invoke::bool_u32(sift_text_bytes_equal as *mut c_void, a.u[2])?,
                59 => a.u[0] = u64::from(crate::plan::node::datum::type_native(a.u[2] as u32)?),
                60 => a.u[0] = invoke::bool_ptr_ptr(sift_agg_key_generic as *mut c_void, p0, p1)?,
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
pub fn cte_columns(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p, co, e] = [a.p[0], a.p[1], a.p[2]];
    a.u[0] = match a.u[0] {
        1 => u64::from(
            invoke::bool_ptr_ptr_ptr(sift_agg_star_column as *mut c_void, p, e, co)? != 0
                || invoke::bool_ptr_ptr_ptr(sift_agg_unnest_column as *mut c_void, p, e, co)? != 0,
        ),
        3 => invoke::bool_ptr_ptr_bool_ptr(
            sift_agg_star_joined_col as *mut c_void,
            p,
            e,
            u64::from(a.u[1] != 0),
            co,
        )?,
        8 => {
            let mut path = ptr::null_mut::<c_void>();
            let dc =
                invoke::ptr_ptr_ptr(sift_agg_doc_chain as *mut c_void, e, (&raw mut path).cast())?;
            a.u[1] = (path) as usize as u64;
            (dc) as usize as u64
        }
        9 => {
            let mut at: c_int = 0;
            (invoke::ptr_ptr_ptr_ptr(
                sift_agg_doc_present_var as *mut c_void,
                p,
                e,
                (&raw mut at).cast(),
            )?) as usize as u64
        }
        10 => invoke::bool_ptr_ptr_ptr(sift_agg_unnest_column as *mut c_void, p, e, co)?,
        12 => invoke::int_ptr_ptr(sift_agg_unnest_test_vatt as *mut c_void, p, e)?,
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
            let cp = field_pointer(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE);
            let mut oids = ptr::null_mut::<c_void>();
            if has_spec {
                let sp = host_spec::spec_unpack_impl(cp.cast(), ptr::null_mut())?.cast();
                let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
                if rid != 0 {
                    let h = invoke::u32_u32_bool(IndexGetRelation as *mut c_void, rid, 0)?;
                    oids = pg::append_oid(oids, h)?;
                }
                super::summary::free_spec(sp)?;
            } else if is_sc && !cp.is_null() {
                let scs = list_node(cp.cast(), 0);
                for i in 0..list_length(scs.cast()) as i64 {
                    let us = invoke::ptr_ptr(
                        sift_agg_scope_spec_unpack as *mut c_void,
                        list_ptr(scs.cast(), i).cast(),
                    )?;
                    let rid = fd_get(us, FD_SCOPESPEC_RELID);
                    if rid != 0 {
                        let h = invoke::u32_u32_bool(IndexGetRelation as *mut c_void, rid, 0)?;
                        oids = pg::append_oid(oids, h)?;
                    }
                }
            }
            a.p[0] = oids;
        }
        17 => {
            let p = a.p[0];
            if a.u[1] == 1 {
                let rt = fd_ptr(p, FD_AGGPLAN_ROOT);
                let rl = fd_ptr(p, FD_AGGPLAN_REL);
                let wa = fd_ptr(p, FD_AGGPLAN_WHY_AT);
                let relid_i = read::relopt_relid(rl);
                let ra = pg::planner_rte(rt, relid_i)?;
                let rid = fd_get(ra, FD_RANGETBLENTRY_RELID);
                let mut ex = ptr::null_mut::<c_void>();
                invoke::bool_ptr_ptr_ptr(
                    sift_agg_placeholder_values as *mut c_void,
                    p,
                    wa,
                    (&raw mut ex).cast(),
                )?;
                pg::ast_change_vars(ex, relid_i, 1, 0)?;
                let dp = pg::deparse(ex, rid, 0, 0)?;
                a.p[0] = dp;
            } else {
                let why = fd_get(p, FD_AGGPLAN_WHY);
                let rl = fd_ptr(p, FD_AGGPLAN_REL);
                let tup = fd_get(rl, FD_RELOPTINFO_TUPLES);
                invoke::void_ptr_u32_ptr_f64(
                    sift_agg_arm_refused_rows as *mut c_void,
                    c"single".as_ptr().cast_mut().cast(),
                    why,
                    a.p[1],
                    tup,
                )?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
use crate::ile::safety_pred;
