#[cfg(feature = "host-pg")]
pub mod tail;
use super::{op_d, u2p};
use crate::hooks::{
    sift_agg_dim_dense_bytes, sift_agg_dim_rel_readable_lim, sift_agg_ec_equates,
    sift_agg_in_target, sift_agg_join_add_result, sift_agg_join_charge_and_lift,
    sift_agg_join_dim_guards, sift_agg_join_first_quals, sift_agg_join_key_op,
    sift_agg_join_key_prune_one, sift_agg_key_type_ok, sift_agg_key_types_agree,
    sift_agg_pair_expr, sift_agg_std_ec_ops, sift_store_ops_for_oid,
};
use crate::ile::dim_keys::sift_agg_dim_path;
use crate::ile::host_spec;
use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
use crate::ile::safety_pred::agg_planned_virtual_expr_may_raise;
use crate::ile::unique_key::sift_agg_rel_unique_on;
use crate::plan::bridge::ast_helpers;
use crate::plan::cte::cols_api;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, read, struct_size,
};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::pack;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::join::lookup_found::sift_agg_found_planned;
use crate::plan::node::datum::type_generic;
use crate::plan::pb::core::{sift_freg_count, sift_freg_truncate};
use crate::plan::pb::exports::card::{
    sift_agg_dim_cost, sift_agg_lookups_guess, sift_agg_series_column,
};
use crate::plan::pb::exports::{
    sift_agg_arm_refused_by, sift_agg_plan_base_relids, sift_agg_plan_query_ok,
};
use crate::plan::pb::refuse;
use crate::plan::pb::rules::sift_agg_path_is_agg;
use crate::plan::rewrites::partition::sift_agg_join_fact_ok;
use crate::plan::s1::exports::sift_agg_pgexpr_plan_ok;
use crate::plan::spill::ht::genkey_supported;
use crate::plan::tail::rows_out::sift_agg_placeholder_above_join;
use crate::plan::tail::topn_rows::sift_agg_rows_compile;
use crate::plan::unnest::exists::plan::{
    sift_agg_unnest_exists_compile, sift_agg_unnest_exists_cost, sift_agg_unnest_exists_seed,
};
use crate::plan::unnest::plan::sift_agg_unnest_ready;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
pub fn alternativesubplan_subplans(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_ALTERNATIVESUBPLAN_SUBPLANS))
}
pub fn copy(
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let v = pg::ast_copy(a1)?;
    let nr = read::var_nulling(v);
    let rr = fd_ptr(a2, FD_RELOPTINFO_RELIDS);
    let inter = pg::bms_intersect(nr.cast(), rr)?;
    fd_set_ptr(v, FD_VAR_VARNULLINGRELS, inter);
    Ok(v)
}
pub fn function_info(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::function_info(a0)?;
    Ok(ap.strict)
}
pub fn aggplan_spec_ext_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    let ext = fd_ptr(a0, FD_AGGPLAN_SPEC_EXT);
    let dr = fd_ptr(a0, FD_AGGPLAN_DIM_RELS);
    let root = fd_ptr(a0, FD_AGGPLAN_ROOT);
    out[1..3].copy_from_slice(&[ext.cast(), dr.cast()]);
    out[0] = root.cast();
    Ok((out[0].cast(), out[1].cast(), out[2].cast()))
}
pub fn type_native(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let root = fd_ptr(a0, FD_AGGPLAN_ROOT).cast::<sift_abi::HostPlannerInfo>();
    let ok_t = crate::plan::node::datum::type_native(a1 as u32)?
        || (a2 != 0 && type_generic(a1 as u32)? && genkey_supported(a1 as u32)?);
    let raises = u64::from(crate::ile::safety_pred::planned_expr_may_raise_impl(
        root, a3,
    )?);
    Ok(u64::from(ok_t) | (raises << 1))
}
pub fn placeholder_above_join(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_agg_placeholder_above_join as *mut sift_abi::PgNode, a0)
}
pub fn relation_estimates(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let rid = fd_get(a0, FD_RELOPTINFO_RELID);
    let rids = fd_get(a0, FD_RELOPTINFO_RELIDS);
    let tups = fd_get(a0, FD_RELOPTINFO_TUPLES);
    let rows = fd_get(a0, FD_RELOPTINFO_ROWS);
    out[1..4].copy_from_slice(&[rid, rids, tups]);
    out[0] = rows;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn in_target(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(sift_agg_in_target as *mut sift_abi::PgNode, a0, a1)
}
pub fn dim_payload_expr(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0], u[1] = [a1, a2], i = [6]);
    Ok(op_d(10, ap)?.plan.cast())
}
pub fn set_dim_payload_expr(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, a3], u[1] = [a1, a2], i = [7]);
    let _ = op_d(10, ap)?;
    Ok(())
}
pub fn key_types_agree(a0: u64, a1: u64, a2: u64) -> Result<u64, SiftError> {
    invoke::bool_u32_u32_u32(
        sift_agg_key_types_agree as *mut sift_abi::PgNode,
        a0,
        a1,
        a2,
    )
}
pub fn plannerinfo_eq_classes(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_PLANNERINFO_EQ_CLASSES))
}
pub fn ec_equates(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let hc = fd_get(a0, FD_EQUIVALENCECLASS_EC_HAS_CONST);
    let hv = fd_get(a0, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
    let br = fd_get(a0, FD_EQUIVALENCECLASS_EC_BROKEN);
    let ms = fd_get(a0, FD_EQUIVALENCECLASS_EC_MEMBERS);
    let co = fd_get(a0, FD_EQUIVALENCECLASS_EC_COLLATION);
    if hc != 0
        || hv != 0
        || br != 0
        || invoke::bool_ptr(sift_agg_ec_equates as *mut sift_abi::PgNode, a0)? == 0
    {
        return {
            out[0] = 0;
            Ok((out[0], out[1], out[2], out[3]))
        };
    }
    out[1..4].copy_from_slice(&[
        ms,
        co,
        invoke::bool_ptr(sift_agg_std_ec_ops as *mut sift_abi::PgNode, a0)?,
    ]);
    out[0] = 1;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn plain_var(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let ex = fd_get(a0, FD_EQUIVALENCEMEMBER_EM_EXPR);
        let ic = fd_get(a0, FD_EQUIVALENCEMEMBER_EM_IS_CHILD);
        let v = ast_helpers::plain_var_impl(ex as usize as *mut sift_abi::PgNode);
        let eq = if !v.is_null() {
            let tc = pg::type_cache(read::var_type(v), 1)?;
            tc.eq
        } else {
            0
        };
        out[1..4].copy_from_slice(&[ic, eq, ex]);
        Ok(v)
    };
    out[0] = (value?) as usize as u64;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn ext_new(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut xs = fd_ptr(a0, FD_AGGPLAN_XSEED);
    if xs.is_null() {
        xs = host_spec::ext_new_impl()?.cast();
        fd_set_ptr(a0, FD_AGGPLAN_XSEED, xs);
    }
    fd_set(a0, FD_AGGPLAN_EXT_NO_FANOUT, 1);
    Ok(xs)
}
pub fn plan_read_column(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut col = [0u64; 16];
    if !cols_api::plan_read_column_rs(a0, a1, false, col.as_mut_ptr().cast())? {
        return {
            out[0] = 0;
            Ok((out[0], out[1]))
        };
    }
    let base = col.as_ptr().cast();
    let att = fd_get(base, FD_SIFTAGGCOL_ATTNO);
    let ty = fd_get(base, FD_SIFTAGGCOL_TYPID);
    if invoke::bool_u32(sift_agg_key_type_ok as *mut sift_abi::PgNode, ty)? == 0
        || invoke::bool_ptr_ptr(sift_agg_in_target as *mut sift_abi::PgNode, a2, a3)? == 0
    {
        return {
            out[0] = 0;
            Ok((out[0], out[1]))
        };
    }
    out[1] = (att as u32 as u64) | (ty << 32);
    out[0] = 1;
    Ok((out[0], out[1]))
}
pub fn membership(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<(), SiftError> {
    let rid = fd_get(a1, FD_RELOPTINFO_RELID);
    let rids = fd_ptr(a1, FD_RELOPTINFO_RELIDS);
    let cur = fd_get(a0, FD_AGGPLAN_EXT_NO_FANOUT) != 0;
    let keep = cur
        && rid != 0
        && crate::plan::host::client::bitmap(rids.cast()).membership() == 1
        && unsafe {
            sift_agg_rel_unique_on(
                (a1).cast_const().cast(),
                (a3) as i32,
                (a2).cast_const().cast(),
            )
        }
        .map(u64::from)?
            != 0;
    fd_set(a0, FD_AGGPLAN_EXT_NO_FANOUT, u64::from(keep));
    let dr = field_pointer(a0, FD_AGGPLAN_DIM_RELS);
    let nw = pg::append(dr, a1)?;
    fd_set_ptr(a0, FD_AGGPLAN_DIM_RELS, nw);
    Ok(())
}
pub fn features(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let it = fd_get(a0, FD_AGGPLAN_IS_TABLE);
    let ops = fd_ptr(a0, FD_AGGPLAN_OPS);
    let features = inspect::features(ops);
    let morsels = u64::from((features.order & 1) != 0);
    let urr = u64::from((features.json & 8) != 0);
    Ok(u64::from(it != 0) | (morsels << 1) | (urr << 2))
}
pub fn unnest_exists_seed(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(sift_agg_unnest_exists_seed as *mut sift_abi::PgNode, a0, a1)
}
pub fn star_plan_features(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a0, FD_AGGPLAN_PG_INPUT, a1);
    let ops = field_pointer(a0, FD_AGGPLAN_OPS);
    let zn = fd_get(ops, FD_SIFTSTOREOPS_ZONE);
    let features = inspect::features(ops);
    fd_set(
        a0,
        FD_AGGPLAN_CHECK_PATH_AVG,
        u64::from(zn != 0 && (features.json & (1 << 13)) != 0),
    );
    Ok(())
}
pub fn unnest_exists_compile(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let tests = (a4 & 1) != 0;
    let cut_eq = (a4 & 2) != 0;
    let topk = a3 as u32;
    let ok = if tests && topk == 0 {
        invoke::bool_ptr_ptr_ptr(
            sift_agg_unnest_exists_compile as *mut sift_abi::PgNode,
            a0,
            a1,
            a2,
        )? != 0
    } else {
        let c = if topk > 0 {
            invoke::bool_ptr_u32(
                sift_agg_rows_compile as *mut sift_abi::PgNode,
                a0,
                u64::from(topk),
            )? != 0
        } else {
            crate::plan::rewrites::plan::compile_on_impl(a0.cast(), a1, a2)?
        };
        c && (!tests || invoke::bool_ptr(sift_agg_unnest_ready as *mut sift_abi::PgNode, a0)? != 0)
    };
    if !ok {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    let root = fd_ptr(a0, FD_AGGPLAN_ROOT).cast::<sift_abi::HostPlannerInfo>();
    let rel = fd_ptr(a0, FD_AGGPLAN_REL);
    let xs = fd_ptr(a0, FD_AGGPLAN_XSEED);
    let sp = ap_host::fd_addr(a0, FD_AGGPLAN_SPEC);
    let iq = fd_ptr(sp, FD_SIFTAGGSPEC_INDEXQUAL);
    if cut_eq && !iq.is_null() {
        let stripped = invoke::ptr_ptr_ptr(
            sift_agg_strip_safe_json_casts as *mut sift_abi::PgNode,
            a0,
            iq,
        )?;
        if crate::ile::safety_pred::planned_expr_may_raise_after_impl(
            root,
            stripped,
            ptr::null_mut(),
        )? {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
    }
    fd_set(xs, FD_SIFTAGGEXT_CUT_EQUI_ONLY, u64::from(cut_eq));
    if cut_eq {
        fd_set(xs, FD_SIFTAGGEXT_QUALS_FIRST, 0);
    }
    let er = a5 & 0xFFFF_FFFF;
    fd_set(xs, FD_SIFTAGGEXT_EMPTY_READS, er);
    fd_set(xs, FD_SIFTAGGEXT_DIM_EMPTY_NONE, a5 >> 32);
    let fq = if er == 1 {
        invoke::ptr_ptr_ptr(
            sift_agg_join_first_quals as *mut sift_abi::PgNode,
            root.cast(),
            rel,
        )?
    } else {
        ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    fd_set_ptr(xs, FD_SIFTAGGEXT_FIRST_QUALS, fq);
    out[0] = 1;
    Ok(out[0])
}
pub fn set_aggplan_spec_key_share_fields(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    fd_set(a0, FD_AGGPLAN_SPEC_KEY_SHARE, 1.0f64.to_bits());
    fd_set(a0, FD_AGGPLAN_SPEC_KEY_RUNS, 0);
    Ok(())
}
pub fn found_planned(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let it = fd_get(a0, FD_AGGPLAN_IS_TABLE);
    let root = fd_ptr(a0, FD_AGGPLAN_ROOT);
    let ops = fd_ptr(a0, FD_AGGPLAN_OPS);
    let relid = fd_get(a0, FD_AGGPLAN_RELID);
    let ext = fd_ptr(a0, FD_AGGPLAN_SPEC_EXT);
    let rel = fd_ptr(a0, FD_AGGPLAN_REL);
    let f = it == 0
        && invoke::bool_ptr_ptr_u32_ptr_int_ptr(
            sift_agg_found_planned as *mut sift_abi::PgNode,
            root,
            ops,
            relid,
            ext,
            i1 as u64,
            a1,
        )? != 0;
    if !a3.is_null() {
        invoke::void_ptr_ptr_ptr_ptr(
            sift_agg_join_key_prune_one as *mut sift_abi::PgNode,
            a0,
            a3,
            a2,
            a4,
        )?;
    }
    Ok((
        u64::from(f),
        if f {
            0.0f64.to_bits()
        } else {
            invoke::f64_ptr_ptr_ptr(sift_agg_dim_cost as *mut sift_abi::PgNode, root, a1, rel)?
        },
        read::path_rows(a1),
    ))
}
pub fn scope_route_price(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    fd_set(a0, FD_AGGPLAN_LIFT_ROWS, a1);
    if a3 == 0 {
        crate::plan::scope::route_plan::plan::route_price_impl(a0.cast(), f64::from_bits(a2))?;
    } else {
        crate::plan::scope::route_plan::plan::route_attach_impl(a0.cast())?;
    }
    let xs = field_pointer(a0, FD_AGGPLAN_XSEED);
    let rt = fd_get(xs, FD_SIFTAGGEXT_ROW_TESTS);
    out[1] = rt;
    out[2] = if rt != 0 {
        invoke::f64_ptr(sift_agg_unnest_exists_cost as *mut sift_abi::PgNode, a0)?
    } else {
        0.0f64.to_bits()
    };
    out[3] = fd_get(a0, FD_AGGPLAN_SPEC_KEY_SHARE);
    let settings = snapshot::planner_settings();
    out[0] = settings.operator_cost.to_bits();
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn planner_settings(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];

    let value: Result<u64, SiftError> = {
        let settings = snapshot::planner_settings();
        let force = (settings.flags & (1 << 1)) != 0;
        let il = fd_ptr(a0, FD_RELOPTINFO_INDEXLIST);
        let ps = fd_get(a0, FD_RELOPTINFO_PART_SCHEME);
        out[1..3].copy_from_slice(&[il.cast(), fd_ptr(a1, FD_RELOPTINFO_PATHLIST).cast()]);
        Ok(u64::from(force || ps != 0))
    };
    out[0] = (value? as usize as *mut sift_abi::PgNode).cast();
    Ok((out[0].cast(), out[1].cast(), out[2].cast()))
}
pub fn store_ops_for_oid(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let oid = fd_get(a0, FD_INDEXOPTINFO_INDEXOID);
    let ops = invoke::ptr_u32_bool(sift_store_ops_for_oid as *mut sift_abi::PgNode, oid, 0)?;
    Ok(u64::from(
        !ops.is_null() && fd_get(ops, FD_SIFTSTOREOPS_CONN) != 0,
    ))
}
pub fn dim_cost(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::f64_ptr_ptr_ptr(sift_agg_dim_cost as *mut sift_abi::PgNode, a0, a1, a2)
}
pub fn path_total(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    out[1] = read::path_total(a1);
    let dis = inspect::disabled(a1);
    let noted = refuse::arms_noted() && sift_agg_path_is_agg(a1.cast_const().cast());
    let pk = pg::pathkeys_contained(
        field_pointer(a0, FD_PLANNERINFO_QUERY_PATHKEYS),
        field_pointer(a1, FD_PATH_PATHKEYS),
    )?;
    out[0] = dis | (u64::from(noted) << 1) | (pk << 2);
    Ok((out[0], out[1]))
}
pub fn join_fact_ok(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_ptr(sift_agg_join_fact_ok as *mut sift_abi::PgNode, a0, a1)
}
pub fn dim_rel_readable_lim(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ok = false;
    out[1] = invoke::bool_ptr_ptr_ptr(
        sift_agg_dim_rel_readable_lim as *mut sift_abi::PgNode,
        a0,
        a1,
        (&raw mut ok).cast(),
    )?;
    out[2] = u64::from(ok);
    out[0] = u64::from(ok);
    Ok((out[0], out[1]))
}
pub fn plannerinfo_join_info_list(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_PLANNERINFO_JOIN_INFO_LIST))
}
pub fn star_plan_membership(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let jt = fd_get(a0, FD_SPECIALJOININFO_JOINTYPE);
    let sl = fd_get(a0, FD_SPECIALJOININFO_SYN_LEFTHAND);
    let sr = fd_ptr(a0, FD_SPECIALJOININFO_SYN_RIGHTHAND);
    let sing = crate::plan::host::client::bitmap(sr.cast()).membership() == 1;
    Ok((
        jt | (u64::from(sing) << 8),
        if sing {
            crate::plan::host::client::bitmap(sr.cast()).next(-1) as u64
        } else {
            0
        },
        (sr) as usize as u64,
        sl,
    ))
}
pub fn join_for_clauses(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, a1, a2].map(|p| p.cast::<c_void>()), i = [8]);
    Ok(op_d(10, ap)?.action)
}
pub fn expression_info(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let root = fd_ptr(a0, FD_AGGPLAN_ROOT).cast::<sift_abi::HostPlannerInfo>();
    let ext = fd_ptr(a0, FD_AGGPLAN_SPEC_EXT);
    let dr = fd_get(a0, FD_AGGPLAN_DERIVE_RAISES);
    let jo = fd_get(a0, FD_AGGPLAN_JEXPR_ORDER);
    let jlo = fd_get(a0, FD_AGGPLAN_JEXPR_LAST_ORDER);
    let ju = fd_get(a0, FD_AGGPLAN_JEXPR_UNORDERED);
    let sp = ap_host::fd_addr(a0, FD_AGGPLAN_SPEC);
    let gw = fd_ptr(sp, FD_SIFTAGGSPEC_GEN_WRITTEN);
    let ta = pg::expression_info(a1)?;
    let bt = pg::type_base(ta.ty as u32)?;
    let rt = bt;
    let raises = if !root.is_null() {
        unsafe { agg_planned_virtual_expr_may_raise((root).cast(), (a1).cast()) }.map(u64::from)?
            != 0
    } else {
        crate::ile::safety_pred::node_may_raise_impl(a1)?
    };
    let [jrow, jx] = if !ext.is_null() {
        fd_batch(ext, [FD_SIFTAGGEXT_JEXPR_ROW, FD_SIFTAGGEXT_JEXPR])
    } else {
        [0, 0]
    };
    let piped = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(ext));
    let gr = u64::from(cols_api::gen_raises_rs(gw)?);
    let abj = invoke::ptr_ptr(sift_agg_placeholder_above_join as *mut sift_abi::PgNode, a1)?;
    let pgok = invoke::bool_ptr_ptr(
        sift_agg_pgexpr_plan_ok as *mut sift_abi::PgNode,
        root.cast(),
        abj,
    )?;
    let cvc = pg::ast_has_vars(a1)?;
    let nat = u64::from(crate::plan::node::datum::type_native(rt as u32)?);
    let gen_ok = u64::from(a2 != 0 && type_generic(rt as u32)? && genkey_supported(rt as u32)?);
    let jx_raises = u64::from(
        raises
            && jx != 0
            && if !root.is_null() {
                crate::ile::safety_pred::planned_virtual_opt_impl(root, jx as *mut _, false)?
            } else {
                crate::ile::safety_pred::node_may_raise_impl(jx as *mut _)?
            },
    );
    out[1] = (jo as u32 as u64) | ((jlo as u32 as u64) << 32);
    let bits = piped
        | (u64::from(dr != 0) << 1)
        | (gr << 2)
        | (u64::from(raises) << 3)
        | (pgok << 4)
        | (cvc << 5)
        | (nat << 6)
        | (gen_ok << 7)
        | (u64::from(ju != 0) << 8)
        | (u64::from(jrow != 0) << 9)
        | (u64::from(jx != 0) << 10)
        | (jx_raises << 11);
    out[0] = bits | (rt << 32);
    Ok((out[0], out[1]))
}
pub fn pair_expr(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: u64,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let je = invoke::ptr_ptr_ptr(sift_agg_pair_expr as *mut sift_abi::PgNode, a0, a1)?;
    if je.is_null() {
        return {
            out[0] = 0;
            Ok((out[0], out[1]))
        };
    }
    fd_set(a0, FD_AGGPLAN_JEXPR_UNORDERED, u64::from((a2 & 1) != 0));
    fd_set(a0, FD_AGGPLAN_JEXPR_LAST_ORDER, a3 as i32 as i64 as u64);
    let ext = field_pointer(a0, FD_AGGPLAN_SPEC_EXT);
    fd_set(ext, FD_SIFTAGGEXT_JEXPR_ROW, u64::from((a2 & 2) != 0));
    let cur = field_pointer(ext, FD_SIFTAGGEXT_JEXPR);
    let nw = pg::append(cur, je)?;
    fd_set_ptr(ext, FD_SIFTAGGEXT_JEXPR, nw);
    out[1] = list_length(nw.cast()) - 1;
    out[0] = 1;
    Ok((out[0], out[1]))
}
pub fn series_column(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe { sift_agg_series_column((a0).cast(), (a1).cast(), (a2).cast()) }.map(u64::from)
}
pub fn add_star_path(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: u64,
    i1: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    invoke::void_ptr_u32_ptr_ptr_ptr_f64_f64_f64(
        sift_agg_join_add_result as *mut sift_abi::PgNode,
        a0,
        i1 as u32 as u64,
        a1,
        a2,
        a3,
        a4,
        a5,
        f[0].to_bits(),
    )?;
    Ok(())
}
