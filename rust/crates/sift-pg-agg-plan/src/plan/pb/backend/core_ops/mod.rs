//! Core `PBO_*` throwing leaf ops (`1..10`, `1001..1020`) over `ap_host`.

#[cfg(feature = "host-pg")]
pub mod path_properties;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::{copy_string, pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{op_d, p2u, pb_cb, u2p};
use crate::abi::consts::{PVC_INCLUDE_WINDOWFUNCS, PVC_RECURSE_PLACEHOLDERS};
use crate::plan::host::client::SiftApArgs as SiftPbLeafArgs;
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_length, list_ptr,
    pull_vars, read, struct_size,
};
use crate::plan::host::fields::*;
use sift_pg_col::scope_options::{SiftRsScopeRelView, SiftRsScopeSpecView};

use crate::hooks::cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context;
use crate::hooks::rel_secured;
use crate::hooks::score_exprs;
use crate::hooks::sift_cache_register;
use crate::hooks::sift_stats_refusal;
use crate::hooks::sift_table_scope_option;
use crate::hooks::sift_xact_touch;
use crate::ile::bounds::agg_append_and_quals;
use crate::ile::bounds_exists::agg_date_in_range;
use crate::ile::safety_pred::agg_node_has_outer_ref;
use crate::plan::cte::exports::sift_agg_inline_laterals;
use crate::plan::cte::exports::sift_agg_inline_mappings;
use crate::plan::cte::exports::sift_agg_place_dimension_unnests;
use crate::plan::cte::exports::sift_cte_folded_query_cached;
use crate::plan::cte::exports::sift_cte_inlined;
use crate::plan::cte::exports::sift_cte_planner_replaces;
use crate::plan::cte::exports::sift_cte_prune_materialized_outputs;
use crate::plan::cte::exports::sift_cte_quals_ec_safe;
use crate::plan::ir::extract_grain::sift_agg_distinct_semi_scope;
use crate::plan::order::latest::sift_agg_first_value_distinct;
use crate::plan::order::latest::sift_agg_window_cut;
use crate::plan::pb::sift_rs_pb_mut_step;
use crate::plan::pb::sift_rs_pb_walk_step;
use crate::plan::rewrites::flat::sift_agg_flat_decorrelate;
use crate::plan::rewrites::pk_strip::sift_agg_pk_strip;
use crate::plan::scope::route_plan::sift_agg_scope_placed;
use crate::plan::scope::route_plan::sift_agg_scope_planned;
use crate::plan::scope::route_plan::sift_agg_scope_scan_planned;
use crate::plan::scope::route_plan::sift_agg_scope_unread;
use crate::plan::scope::route_plan::sift_plan_extra_children;
use crate::plan::tail::key_push::sift_agg_mark_join_unnest;
use crate::plan::tail::key_push_filter::sift_agg_key_push;
use crate::plan::tail::lateral_arms::sift_agg_lateral_union;
use crate::plan::tail::lateral_union::sift_agg_left_join_partials;

use crate::plan::tail::placeholder::sift_agg_cte_lineage_rewrite;
use crate::plan::tail::placeholder::sift_agg_union_partials;
use crate::plan::tail::rows_out::sift_agg_having_filter_push;
use crate::plan::tail::topk_hooks::sift_agg_distinct_key_presence;
use crate::plan::tail::topk_hooks::sift_agg_invert_parents;
use crate::plan::unnest::exists::inits::sift_agg_exists_lookup_rewrite;

use crate::plan::host::externs::tuplestore_tuple_count;
use sift_pg_agg_abi::externs::compute_parallel_worker;
use sift_pg_agg_abi::externs::pnstrdup;

use crate::pg::externs::appendBinaryStringInfo;
use crate::pg::externs::get_am_name;
use crate::pg::externs::get_rel_name;
use sift_pg_agg_abi::externs::sift_scope_am_pairs;

unsafe extern "C" {
    pub fn sift_col_options_scope(rel: *mut c_void) -> *const core::ffi::c_char;
    pub fn pg_analyze_and_rewrite_fixedparams(
        raw: *mut c_void,
        sql: *const c_void,
        ptypes: *const c_void,
        n: c_int,
        qe: *mut c_void,
    ) -> *mut c_void;
    pub fn pg_plan_queries(
        qts: *mut c_void,
        sql: *const c_void,
        copts: c_int,
        pms: *mut c_void,
    ) -> *mut c_void;
    pub fn ExecCheckPermissions(rt: *mut c_void, pi: *mut c_void, erep: bool) -> bool;
}

pub fn fill_scope_rel(dst: *mut c_void, v: &SiftRsScopeRelView) -> Result<(), SiftError> {
    let dup = |p: *const core::ffi::c_char| -> Result<u64, SiftError> {
        if p.is_null() {
            Ok(0)
        } else {
            Ok(p2u(copy_string(p.cast_mut().cast())?))
        }
    };
    fd_set_batch(
        dst,
        [
            (FD_SIFTSCOPEREL_SCHEMA, dup(v.schema)?),
            (FD_SIFTSCOPEREL_NAME, dup(v.name)?),
            (FD_SIFTSCOPEREL_A, dup(v.a)?),
            (FD_SIFTSCOPEREL_B, dup(v.b)?),
        ],
    );
    fd_set(dst, FD_SIFTSCOPEREL_INDEX_NAME, dup(v.index_name)?);
    Ok(())
}

pub unsafe extern "C" fn ap_pb_walk_tramp(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    let mut stop = false;
    // SAFETY: forwarded from `ap_walk_mut_op` with valid `ctx`, `st`, `err`.
    let rc = unsafe { sift_rs_pb_walk_step(ctx, node, &mut stop, err) };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
        return true;
    }
    stop
}

pub unsafe extern "C" fn ap_pb_mut_tramp(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: forwarded from `ap_walk_mut_op` with valid `ctx`, `st`, `err`.
    let rc = unsafe { sift_rs_pb_mut_step(ctx, node, &mut out, err) };
    if rc != SiftStatus::Ok {
        unsafe { *st = rc };
        return node;
    }
    out
}

pub fn expression_vars(expr: *mut c_void) -> Result<*mut c_void, SiftError> {
    pull_vars(expr, PVC_RECURSE_PLACEHOLDERS)
}

pub fn window_vars(expr: *mut c_void) -> Result<*mut c_void, SiftError> {
    pull_vars(expr, PVC_INCLUDE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS)
}

pub fn vars_within(
    root: *mut c_void,
    expr: *mut c_void,
    relids: *mut c_void,
) -> Result<bool, SiftError> {
    use crate::plan::host::client::bitmap;
    Ok(bitmap(pg_leaf::ast_varnos(expr, root)?).subset(bitmap(relids)))
}

pub fn param_ids(expr: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        super::sift_range::pull_paramids,
        ptr_ptr,
        p2u(expr)
    )?))
}

pub fn clause_vars(clauses: *mut c_void) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let actual = pg_leaf::ast_actual_clauses(clauses, 0)?;
    Ok((expression_vars(actual)?, actual))
}

pub fn unique_vars(expr: *mut c_void) -> Result<*mut c_void, SiftError> {
    let vars = expression_vars(expr)?;
    let mut unique = ptr::null_mut();
    for i in 0..list_length(vars) as i64 {
        unique = pg_leaf::append_unique(unique, u2p(list_ptr(vars, i)))?;
    }
    Ok(unique)
}

pub fn array_column_count(expr: *mut c_void) -> Result<u64, SiftError> {
    let vars = pull_vars(expr, 0)?;
    let mut columns = ptr::null_mut();
    let low = i64::from(crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT);
    for i in 0..list_length(vars) as i64 {
        let var = list_ptr(vars, i);
        if pg_leaf::type_is_array(read::var_type(var) as u32)? != 0 {
            columns = pg_leaf::bms_add_member(columns, read::var_attno(var) as i64 - low)?;
        }
    }
    Ok(crate::plan::host::client::bitmap(columns).count())
}

pub fn remap_columns(
    expr: *mut c_void,
    columns: *mut c_void,
    relid: u64,
) -> Result<*mut c_void, SiftError> {
    let attrs = pg_leaf::ast_varattnos(expr, 1)?;
    let result = if columns.is_null() {
        attrs
    } else {
        pg_leaf::bms_add_members(columns, attrs)?
    };
    pg_leaf::ast_change_vars(expr, 1, relid, 0)?;
    Ok(result)
}

pub fn sort_group_ref(target: *mut c_void, index: i64) -> u64 {
    let refs = fd_get(target, FD_PATHTARGET_SORTGROUPREFS);
    if refs == 0 {
        0
    } else {
        arr_rw(u2p(refs), 4, index as u64, false, 0)
    }
}

pub fn expr_build(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    a.p[0] = match a.u[0] {
        0 => {
            let gf = pg_leaf::make_or_copy(38, core::ptr::null_mut())?;
            let cp = pg_leaf::ast_copy(a.p[0])?;
            let args = pg_leaf::list1(cp)?;
            let refs = pg_leaf::int_list(a.u[1] as i32 as i64)?;
            fd_set(gf, FD_GROUPINGFUNC_ARGS, p2u(args));
            fd_set(gf, FD_GROUPINGFUNC_REFS, p2u(refs));
            fd_set(gf, FD_GROUPINGFUNC_LOCATION, (-1i64) as u64);
            gf
        }
        1 => {
            let zero = pg_leaf::make_const(23, -1, 0, 4, 0, 0, 1)?;
            let h = pg_leaf::make_op(96, 16, 0, a.p[0], zero, 0, 0, 1)?;
            let cp = pg_leaf::ast_copy(a.p[1])?;
            u2p(crate::plan::bridge::ast_helpers::case_when_impl(
                p2u(h),
                p2u(cp),
            )?)
        }
        2 => pg_leaf::null_const(a.u[1], a.i[0], a.u[2])?,
        3 => {
            let v = pg_leaf::ast_copy(a.p[0])?;
            fd_set(v, FD_VAR_VARNO, 1);
            fd_set(v, FD_VAR_VARNOSYN, 1);
            v
        }
        4 => {
            read_fields!(
                a.p[0],
                pt = FD_PARAM_PARAMTYPE,
                pm = FD_PARAM_PARAMTYPMOD,
                pc = FD_PARAM_PARAMCOLLID
            );
            let ti = pg_leaf::type_layout(pt as u32)?;
            let (len, bv) = (ti.len, ti.byval != 0);
            let val = if pt == 25 || pt == 1043 || pt == 1042 {
                let ta = pg_leaf::text_datum(c"".as_ptr().cast_mut().cast())?;
                ta
            } else if pt == 2950 {
                p2u(pg_leaf::alloc_zero(16)?)
            } else if pt == 1700 {
                let na = pg_leaf::numeric(0)?;
                na
            } else if !bv {
                return Ok({
                    a.p[0] = pg_leaf::ast_copy(a.p[0])?;
                });
            } else {
                0
            };
            pg_leaf::make_const(pt, pm as i64, pc, len, val, 0, u64::from(bv))?
        }
        _ => ptr::null_mut(),
    };
    Ok(())
}
pub fn walk_mut(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match a.u[0] {
        0 => a.u[0] = pg_leaf::walk_expr(a.p[0], ap_pb_walk_tramp as *mut c_void, a.p[1])?,
        1 => {
            a.u[0] = pg_leaf::walk_query(
                a.p[0],
                ap_pb_walk_tramp as *mut c_void,
                a.p[1],
                a.i[0] as i32,
            )?
        }
        _ => a.p[0] = pg_leaf::mutate_expr(a.p[0], ap_pb_mut_tramp as *mut c_void, a.p[1])?,
    }
    Ok(())
}
pub fn str(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if a.u[0] == 0 {
        a.p[0] = pg_leaf::duplicate_n(a.p[0], a.u[1])?;
    } else {
        invoke::call!(
            appendBinaryStringInfo,
            void_ptr_ptr_u32,
            p2u(a.p[0]),
            p2u(a.p[1]),
            a.u[1]
        )?;
    }
    Ok(())
}
pub fn ereport(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(ap, p = [a.p[0], a.p[1]]);
    let _ = op_d(1, 9, ap)?;
    Ok(())
}
pub fn cat_str(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let p = match a.u[0] {
        0 => pg_leaf::operator_info(a.u[1])?.name,
        1 => {
            let ap = pg_leaf::attribute_name(a.u[1], a.i[0], 1)?;
            ap
        }
        2 => pg_leaf::relation_name(a.u[1])?,
        4 => pg_leaf::function_info(a.u[1])?.name,
        6 => pg_leaf::quote_name(a.p[0])?,
        _ => ptr::null_mut(),
    };
    *a = SiftPbLeafArgs::default().with_p(&[p]);
    Ok(())
}
