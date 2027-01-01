#![cfg(feature = "host-pg")]
use super::u2p;
use crate::hooks::{sift_col_eq_pred, sift_dkey_datum_type, sift_text_bytes_equal, store_ops_for_oid};
use crate::ile::exists_split::{
    exists_test_dim_of_impl, sift_agg_exists_filters_late, sift_agg_exists_split_values, test_dim_of_sp_impl,
};
use crate::ile::jsonb::{sift_agg_has_jsonb_srf, sift_agg_quiet_param, sift_agg_strip_safe_json_casts};
use crate::ile::jsonb_exact::sift_agg_cte_body_exact_bounded;
use crate::ile::keys_src::{sift_agg_plan_bind, sift_agg_rel_sources_alloc};
use crate::ile::safety::agg_aggref_trans_raises;
use crate::ile::unique_key::{sift_agg_rel_unique_on, sift_agg_unique_key};
use crate::ile::{host_spec, safety};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells_spill::{sift_agg_elems_rte, sift_agg_elems_seed};
use crate::plan::cte::cols_api::{plan_column_rs, plan_doc_column_rs, plan_read_column_rs};
use crate::plan::expr::coalesce::sift_agg_jsonb_number_cast;
use crate::plan::expr::compile::{case_count_pred, vn_rewrite_aggs_opts_impl, vn_rewrite_target_opts_impl};
use crate::plan::fuse::exec_safety::agg_lookup_skip_unsafe;
use crate::plan::host::client::{fd_addr, fd_get, fd_ptr, fd_set_ptr, field_pointer, list_node, read, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::extern_param;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::join::pg::u64_p;
use crate::plan::join::search::exports::placeholder_is_expr;
use crate::plan::node::datum::{sift_agg_key_generic, type_generic};
use crate::plan::pb::exports::card::{
    sift_cte_resolve_values_rtes, sift_gset_having_safe, sift_gset_strip_bounded_arith,
};
use crate::plan::pb::exports::join::sift_agg_tests_split;
use crate::plan::pb::exports::{sift_agg_arm_refused_rows, sift_agg_plan_query_ok, sift_agg_refuse};
use crate::plan::pb::refuse;
use crate::plan::qual::exports::{sift_agg_doc_chain, sift_agg_json_member, sift_agg_json_text_unambiguous};
use crate::plan::qual::filter::{guarded_qual_impl, sift_agg_doc_present_var};
use crate::plan::qual::scan_bounds::{
    sift_agg_cells_month_key_ok, sift_agg_cells_vqual_dict_var, table_elems_seed, two_const_double,
};
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::columns;
use crate::plan::tail::key_push::sift_agg_distinct_tests;
use crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::elements::elem_reads_as_vars_impl;
use crate::plan::unnest::exists::plan::unnest_test_vatt_impl;
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use core::ffi::{c_int, c_void};
use core::ptr;
use safety::{agg_query_dropped_may_raise, agg_query_has_outer_refs};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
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
            a.root = if sub == 2 {
                planner::pg_try(|| unsafe { sift_agg_rel_sources_alloc(left.cast(), right.cast(), out.cast()) })?.cast()
            } else {
                let var = sift_agg_doc_present_var as *mut PgNode;
                invoke::ptr_ptr_ptr_ptr(var, left.cast(), right.cast(), out.cast())?.cast()
            };
            a.kind = i64::from(result);
        }
        4 => {
            invoke::source_close(a.root.cast(), u64::from(a.kind != 0))?;
        }
        5 => {
            let (ap, rel, inp, out) = unsafe {
                (
                    a.root.cast::<crate::plan::abi::rewrite::CAggPlan>().as_mut(),
                    PgListRef::from_raw(a.relation.cast()),
                    PgRef::from_raw(a.input.cast()),
                    PgListRef::from_raw(a.output.cast()),
                )
            };
            if let Some(ap) = ap {
                crate::plan::rewrites::plan_paths::add_join_path_impl(ap, rel, inp, out, a.rows, a.startup, a.total)?;
            }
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
            a.root = v as *mut _;
            a.relation = k as *mut _;
        }
        9 => match a.kind {
            0 => a.action = u64::from(refuse::arms_noted()),
            1 => {
                unsafe {
                    sift_agg_arm_refused_rows(
                        PgRef::from_raw(a.relation.cast()),
                        (a.expression) as u32,
                        PgRef::from_raw(a.root.cast()),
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
                        sift_agg_refuse(a.root.cast(), (a.expression) as u32, a.relation.cast(), a.rows, a.startup);
                    })
                }?;
            }
        },
        10 => {
            let [p0, p1] = [a.root.cast::<sift_abi::HostPlannerInfo>(), a.relation.cast::<sift_abi::HostPlannerInfo>()];
            if a.kind == 15 {
                a.root = crate::ile::safety::initplan_of_impl(p0, p1.cast())?.cast();
            } else {
                a.action = match a.kind {
                    0 => u64::from(safety::node_may_raise_impl(p0.cast())?),
                    1 => u64::from(safety::node_quiet_impl(p0.cast())?),
                    2 => u64::from(safety::node_alone_impl(p0.cast())?),
                    3 => u64::from(safety::node_has_extern_param_impl(p0.cast_const().cast())?),
                    4 => u64::from(safety::outer_refs_node_impl(p0.cast_const().cast(), a.attribute as c_int)?),
                    5 => i64::from(safety::op_strategy_impl(a.expression as u32, a.type_id as u32)?) as u64,
                    6 => u64::from(safety::planned_expr_may_raise_after_impl(p0, p1.cast(), ptr::null_mut())?),
                    7 => u64::from(crate::ile::safety::planned_rinfos_may_raise_impl(p0, p1.cast())?),
                    8 => u64::from(safety::planned_virtual_opt_impl(p0, p1.cast(), false)?),
                    9 => u64::from(safety::query_expr_may_raise_impl(p0.cast(), p1.cast())?),
                    10 => u64::from(safety::query_qual_may_raise_impl(p0.cast(), p1.cast())?),
                    11 => unsafe { pg_try_call(|| u64::from(agg_query_has_outer_refs(PgRef::from_raw(p0.cast())))) }?,
                    12 => u64::from(crate::ile::safety::query_reads_rls_impl(p0.cast_const().cast())?),
                    13 => u64::from(crate::ile::safety::rte_has_rls_impl(
                        p0.cast_const().cast(),
                        p1.cast_const().cast(),
                        false,
                    )?),
                    14 => unsafe {
                        pg_try_call(|| u64::from(agg_lookup_skip_unsafe(p0.cast(), a.attribute != 0, p1.cast())))
                    }?,
                    _ => u64::from(safety::initplan_ok_impl(p0, p1.cast())?),
                };
            }
        }
        11 => match a.kind {
            0 => {
                let (pred, res) = case_count_pred(a.root.cast(), a.attribute != 0)?;
                a.root = pred.cast_mut().cast();
                a.relation = if pred.is_null() { ptr::null_mut() } else { res as *mut _ };
            }
            1 => {
                a.action = crate::plan::host::invoke::bool_ptr_int(
                    sift_agg_cells_month_key_ok as *mut PgNode,
                    a.root.cast(),
                    a.attribute as u64,
                )?
            }
            2 => {
                a.root =
                    (unsafe { pg_try_call(|| sift_agg_cells_vqual_dict_var(a.root.cast()) as *mut PgNode) }?).cast()
            }
            3 => {
                let value = two_const_double(unsafe { PgRef::from_raw(a.root.cast()) })?;
                a.action = u64::from(value.is_some());
                a.rows = value.unwrap_or_default();
            }
            4 => {
                // SAFETY: the caller passes an expression or NULL.
                let array = unsafe { PgRef::from_raw(a.root.cast()) };
                a.action = crate::plan::pb::card::const_array_len_rs(array)?.into()
            }
            5 => {
                a.action = u64::from(unsafe {
                    pg_try_call(|| {
                        sift_col_eq_pred(
                            a.attribute as i32,
                            &*a.root.cast(),
                            &mut *a.relation.cast(),
                            &mut *a.input.cast(),
                        )
                    })
                }?)
            }
            6 => a.rows = crate::plan::pb::read::sift_agg_fetch_cost(a.attribute != 0),
            7 => {
                // SAFETY: the caller passes the PlannerInfo and one of its relations.
                let (root, rel) = unsafe { (PgRef::from_raw(a.root.cast()), PgRef::from_raw(a.relation.cast())) };
                let rel = rel.ok_or_else(|| SiftError::invariant("the read cost needs a relation"))?;
                a.rows = crate::plan::pb::read::native_read_cost_rs(root, rel)?
            }
            9 => a.root = crate::ile::util::rel_card_view_impl(a.expression as u32, a.attribute != 0)? as *mut _,
            10 | 11 => {
                a.action =
                    i64::from(crate::ile::util::rel_card_leaf_impl(a.expression as u32, a.attribute as i32)?) as u64
            }
            _ => return Ok(false),
        },
        12 => {
            let [p0, p1, p2, p3] = [a.root, a.relation.cast(), a.input.cast(), a.output.cast()];
            let pair = |target| invoke::ptr_ptr_ptr(target, p0.cast(), p1.cast()).map(|p| p.cast::<c_void>());
            match a.expression {
                11 => {
                    a.root = (unsafe { sift_agg_exists_split_values((p0).cast_const().cast()) }
                        .map(|p| p.cast::<PgNode>())?)
                    .cast()
                }
                12 => {
                    let dm = fd_addr(a.root.cast(), FD_SIFTAGGJOINSHAPE_DIM)
                        .wrapping_byte_add(((a.kind as u64) * struct_size(SZ_SIFTAGGJOINDIM)) as usize);
                    a.root = field_pointer(dm.cast_const().cast(), FD_SIFTAGGJOINDIM_ON);
                }
                15 => a.root = u2p(invoke::source_open(a.type_id, u64::from(a.kind != 0))?).cast(),
                17 => {
                    a.action = unsafe {
                        sift_agg_plan_bind(
                            PgRef::from_raw(p0.cast()),
                            (p1).cast_const().cast(),
                            PgRef::from_raw(p2.cast()),
                        )
                    }
                    .map(u64::from)?
                }
                18 => {
                    let (ap, extra, gexprs) = unsafe {
                        (
                            p0.cast::<crate::plan::abi::rewrite::CAggPlan>().as_mut(),
                            PgRef::from_raw(p1.cast()),
                            PgListRef::from_raw(p2.cast()),
                        )
                    };
                    a.action = u64::from(match ap {
                        Some(ap) => crate::plan::rewrites::plan::compile_on_impl(ap, extra, gexprs)?,
                        None => false,
                    });
                }
                20 => {
                    // SAFETY: the request names a planner state and one of its relations.
                    let (root, rel) = unsafe { (PgRef::from_raw(p0.cast()), PgRef::from_raw(p1.cast())) };
                    a.action = u64::from(crate::plan::pb::core::plan_fact_ok_rs(root, rel)?);
                }
                21 => {
                    a.action = u64::from(unsafe {
                        sift_agg_plan_query_ok(PgRef::from_raw(p0.cast()), PgRef::from_raw(p1.cast()))
                    }?);
                }
                22 => {
                    // SAFETY: the request names a planner state and one of its relations.
                    let (root, rel) = unsafe { (PgRef::from_raw(p0.cast()), PgRef::from_raw(p1.cast())) };
                    a.root = crate::plan::pb::core::plan_base_relids_rs(root, rel)?.as_ptr().cast();
                }
                23 => {
                    // SAFETY: the request names a planner state.
                    let root = unsafe { PgRef::from_raw(p0.cast()) };
                    a.root = crate::plan::pb::core::group_exprs_of_rs(root)?.as_ptr().cast();
                }
                24 => a.root = host_spec::ext_new_impl()?.cast(),
                op @ (25 | 26) => {
                    let f = if op == 25 { plan_column_rs } else { plan_read_column_rs };
                    // SAFETY: `p2` points to a writable `CSiftAggCol` from the host request.
                    a.action = u64::from(f(p0.cast(), p1.cast(), a.kind != 0, unsafe { &mut *p2.cast() })?);
                }
                // SAFETY: `p2` points to a writable `CSiftAggCol` from the host request.
                27 => {
                    a.action =
                        u64::from(plan_doc_column_rs(p0.cast(), (p1) as usize as u64, unsafe { &mut *p2.cast() })?)
                }
                28 => {
                    let column = unsafe { columns::column(&mut *p0.cast::<CAggPlan>(), p1.cast())? };
                    a.action = column.map_or(0, |column| {
                        unsafe { p2.cast::<CSiftAggCol>().write(column) };
                        1
                    });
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
                    let (ty, fl, kd, att) = (a.type_id as u32, a.flags as u32, a.kind as i32, a.attribute as i32);
                    a.action = unsafe { pg_try_call(|| u64::from(sift_agg_unique_key(ty, fl, kd, att, p0.cast()))) }?;
                }
                33 => a.action = u64::from(sift_agg_is_lateral_arm_case(p0.cast(), p1.cast())?),
                34 => {
                    // SAFETY: request carries null or a live `CAggPlan` pointer.
                    let (ok, values) = placeholder_values_impl(unsafe { p0.cast::<CAggPlan>().as_ref() }, u64_p(p1))?;
                    a.action = u64::from(ok);
                    a.input = crate::pg::node_ptr(values).cast();
                }
                35 => a.root = u2p(crate::plan::tail::rows_out::below_join_strip_mut(p0.cast())?).cast(),
                36 => a.root = crate::plan::tail::rows_out::placeholder_unwrap_impl(p0.cast(), p1.cast())?.cast(),
                37 => a.action = u64::from(placeholder_is_expr(p0.cast(), p1.cast())?),
                38 => {
                    let target = unsafe { PgRef::from_raw(p0.cast()) };
                    a.root = vn_rewrite_target_opts_impl(target, true)?.cast();
                }
                39 => a.root = vn_rewrite_aggs_opts_impl(p0.cast(), true)?.cast(),
                41 => a.root = exists_test_dim_of_impl(p0.cast(), p1.cast())?.cast_mut().cast(),
                42 => a.root = test_dim_of_sp_impl(p0.cast(), p1.cast())?.cast_mut().cast(),
                43 => {
                    a.action =
                        unsafe { sift_agg_exists_filters_late((p0).cast_const().cast(), p1.cast()) }.map(u64::from)?
                }
                44 => a.root = guarded_qual_impl(p0.cast(), p1.cast(), p2.cast())?.cast(),
                45 => a.root = (pair(sift_agg_strip_safe_json_casts as *mut _)?).cast(),
                48 => a.action = unsafe { pg_try_call(|| u64::from(sift_agg_json_text_unambiguous(p0.cast()))) }?,
                49 => {
                    a.action =
                        unsafe { pg_try_call(|| u64::from(sift_agg_elems_rte(p0.cast(), p1.cast(), &mut *p2.cast()))) }?
                }
                50 => {
                    let key = if p2.is_null() { None } else { Some(unsafe { core::ffi::CStr::from_ptr(p2.cast()) }) };
                    let names = unsafe {
                        pg_try_call(|| sift_agg_elems_seed(&*p0.cast(), &mut *p1.cast(), key, a.kind as i32))
                    }??;
                    if let Some(list) = names {
                        unsafe { p3.cast::<*mut sift_abi::PgList>().write(list.as_ptr().cast()) };
                    }
                    a.action = u64::from(names.is_some());
                }
                51 => a.action = u64::from(unsafe { table_elems_seed(p0.cast(), p1.cast(), p2.cast(), p3.cast()) }?),
                52 => a.root = (sift_agg_distinct_tests(p0.cast())?.cast::<PgNode>()).cast(),
                54 => a.root = single_rel_query_impl(p0.cast(), p1.cast(), u64_p(p2), p3.cast())?.cast(),
                58 => a.action = unsafe { pg_try_call(|| u64::from(sift_text_bytes_equal((a.type_id) as u32))) }?,
                59 => a.action = u64::from(crate::plan::node::datum::type_native(a.type_id as u32)?),
                60 => a.action = unsafe { pg_try_call(|| u64::from(sift_agg_key_generic(&*p0.cast(), &*p1.cast()))) }?,
                action => {
                    return Err(SiftError::invariant(format!("sift planner: no action {action}")));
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
        1 | 3 | 10 => {
            // SAFETY: these column operations borrow the live plan, expression and output for this call.
            let column = unsafe {
                let plan = &mut *p.cast::<CAggPlan>();
                let expr = PgRef::from_raw(e.cast());
                match a.kind {
                    1 => match columns::column(plan, e.cast())? {
                        Some(column) => Some(column),
                        None => unnest_column_inner(plan, expr)?,
                    },
                    3 => columns::joined_column(plan, expr, a.numeric_paths != 0)?,
                    _ => unnest_column_inner(plan, expr)?,
                }
            };
            if let Some(column) = column {
                unsafe { co.cast::<CSiftAggCol>().write(column) };
                1
            } else {
                0
            }
        }
        8 => {
            let mut path = ptr::null_mut::<PgNode>();
            let dc =
                unsafe { pg_try_call(|| (sift_agg_doc_chain(e.cast(), (&raw mut path).cast())).cast::<PgNode>()) }?;
            a.numeric_paths = (path) as usize as u64;
            (dc) as usize as u64
        }
        9 => {
            let mut at: c_int = 0;
            (unsafe {
                pg_try_call(|| (sift_agg_doc_present_var(p.cast(), e.cast(), (&raw mut at).cast())).cast::<PgNode>())
            }?) as usize as u64
        }
        12 => (unsafe { unnest_test_vatt_impl(&mut *p.cast::<CAggPlan>(), PgRef::from_raw(e.cast()))? }) as i64 as u64,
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
                    let h = crate::plan::host::pg::index_relation(rid, 0)?;
                    oids = pg::append_oid(oids.cast(), h)?.cast();
                }
                super::summary::free_spec(sp)?;
            } else if is_sc && !cp.is_null() {
                let scs = list_node(cp.cast(), 0);
                for i_item in crate::plan::host::client::list_ptrs(scs.cast()) {
                    let us = (crate::plan::pb::range_win::scope_spec_unpack_rs(i_item.cast_const().cast())?)
                        .cast::<PgNode>();
                    let rid = fd_get(us, FD_SCOPESPEC_RELID);
                    if rid != 0 {
                        let h = crate::plan::host::pg::index_relation(rid, 0)?;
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
                // SAFETY: `p` is null or a live `CAggPlan` pointer from the host request.
                let ex = crate::pg::node_ptr(
                    placeholder_values_impl(unsafe { p.cast::<CAggPlan>().as_ref() }, u64_p(wa))?.1,
                );
                pg::ast_change_vars(ex.cast(), relid_i, 1, 0)?;
                let dp = pg::deparse(ex.cast(), rid, 0, 0)?;
                a.plan = dp.cast();
            } else {
                let why = fd_get(p.cast_const().cast(), FD_AGGPLAN_WHY);
                let rl = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_REL);
                let tup = fd_get(rl, FD_RELOPTINFO_TUPLES);
                unsafe {
                    sift_agg_arm_refused_rows(
                        PgRef::from_raw((c"single".as_ptr().cast_mut()).cast()),
                        (why) as u32,
                        PgRef::from_raw(a.input.cast()),
                        f64::from_bits(tup),
                    )
                }?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
