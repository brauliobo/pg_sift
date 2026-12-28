#[cfg(feature = "host-pg")]
pub mod path_properties;
#[cfg(feature = "host-pg")]
pub mod tail;
use crate::abi::consts::{PVC_INCLUDE_WINDOWFUNCS, PVC_RECURSE_PLACEHOLDERS};
use crate::hooks::{
    cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context, rel_secured,
    score_exprs, sift_cache_register, sift_stats_refusal, sift_table_scope_option, sift_xact_touch,
};
use crate::ile::bounds::agg_append_and_quals;
use crate::ile::bounds_exists::agg_date_in_range;
use crate::pg::externs::{appendBinaryStringInfo, get_am_name, get_rel_name};
use crate::plan::cte::exports::{
    sift_agg_inline_laterals, sift_agg_inline_mappings, sift_agg_place_dimension_unnests,
    sift_cte_folded_query_cached, sift_cte_inlined, sift_cte_planner_replaces,
    sift_cte_prune_materialized_outputs, sift_cte_quals_ec_safe,
};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, list_length, list_ptr, pull_vars, read, struct_size,
};
use crate::plan::host::externs::tuplestore_tuple_count;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::copy_string;
use crate::plan::host::{invoke, pg};
use crate::plan::ir::extract_grain::sift_agg_distinct_semi_scope;
use crate::plan::order::latest::{sift_agg_first_value_distinct, sift_agg_window_cut};
use crate::plan::pb::backend::{op_d, pb_cb, u2p};
use crate::plan::pb::{sift_rs_pb_mut_step, sift_rs_pb_walk_step};
use crate::plan::rewrites::flat::sift_agg_flat_decorrelate;
use crate::plan::scope::route_plan::{
    sift_agg_scope_placed, sift_agg_scope_planned, sift_agg_scope_scan_planned,
    sift_agg_scope_unread, sift_plan_extra_children,
};
use crate::plan::tail::key_push::sift_agg_mark_join_unnest;
use crate::plan::tail::key_push_filter::sift_agg_key_push;
use crate::plan::tail::lateral_arms::sift_agg_lateral_union;
use crate::plan::tail::lateral_union::sift_agg_left_join_partials;
use crate::plan::tail::placeholder::{sift_agg_cte_lineage_rewrite, sift_agg_union_partials};
use crate::plan::tail::rows_out::sift_agg_having_filter_push;
use crate::plan::tail::topk_hooks::{sift_agg_distinct_key_presence, sift_agg_invert_parents};
use crate::plan::unnest::exists::inits::sift_agg_exists_lookup_rewrite;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgBitmapset, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{compute_parallel_worker, pnstrdup, sift_scope_am_pairs};
use sift_pg_col::scope_options::{SiftRsScopeRelView, SiftRsScopeSpecView};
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
pub fn fill_scope_rel(dst: *mut sift_abi::PgNode, v: &SiftRsScopeRelView) -> Result<(), SiftError> {
    let dup = |p: *const core::ffi::c_char| -> Result<*mut sift_abi::PgNode, SiftError> {
        if p.is_null() {
            Ok(core::ptr::null_mut())
        } else {
            Ok(copy_string(p.cast_mut().cast())?)
        }
    };
    fd_set_ptr(dst, FD_SIFTSCOPEREL_SCHEMA, dup(v.schema)?);
    fd_set_ptr(dst, FD_SIFTSCOPEREL_NAME, dup(v.name)?);
    fd_set_ptr(dst, FD_SIFTSCOPEREL_A, dup(v.a)?);
    fd_set_ptr(dst, FD_SIFTSCOPEREL_B, dup(v.b)?);
    fd_set_ptr(dst, FD_SIFTSCOPEREL_INDEX_NAME, dup(v.index_name)?);
    Ok(())
}
pub unsafe extern "C" fn ap_pb_walk_tramp(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut stop = false;
        let rc = crate::guard::run_ffi(err, || {
            sift_rs_pb_walk_step(ctx.cast(), node.cast(), &mut stop)
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return true;
        }
        stop
    }
}
pub unsafe extern "C" fn ap_pb_mut_tramp(
    node: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut out = ptr::null_mut();
        let rc = crate::guard::run_ffi(err, || {
            sift_rs_pb_mut_step(ctx.cast(), node.cast(), &mut out)
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return node;
        }
        out.cast()
    }
}
pub fn expression_vars(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pull_vars(expr, PVC_RECURSE_PLACEHOLDERS)
}
pub fn window_vars(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pull_vars(expr, PVC_INCLUDE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS)
}
pub fn vars_within(
    root: *mut sift_abi::PgNode,
    expr: *mut sift_abi::PgNode,
    relids: *mut PgBitmapset,
) -> Result<bool, SiftError> {
    use crate::plan::host::client::bitmap;
    Ok(bitmap(pg::ast_varnos(expr, root)?.cast()).subset(bitmap(relids)))
}
pub fn param_ids(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr(
        crate::plan::pb::backend::sift_range::pull_paramids as *mut sift_abi::PgNode,
        expr,
    )?)
}
pub fn clause_vars(
    clauses: *mut sift_abi::PgList,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let actual = pg::ast_actual_clauses(clauses.cast(), 0)?;
    Ok((expression_vars(actual)?, actual))
}
pub fn unique_vars(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let vars = expression_vars(expr)?;
    let mut unique = ptr::null_mut();
    for i in 0..list_length(vars.cast()) as i64 {
        unique = pg::append_unique(unique, list_node(vars.cast(), i).cast())?;
    }
    Ok(unique)
}
pub fn array_column_count(expr: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let vars = pull_vars(expr, 0)?;
    let mut columns = ptr::null_mut();
    let low = i64::from(crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT);
    for i in 0..list_length(vars.cast()) as i64 {
        let var = list_ptr(vars.cast(), i).cast::<c_void>();
        if pg::type_is_array(read::var_type(var) as u32)? != 0 {
            columns = pg::bms_add_member(columns, read::var_attno(var) as i64 - low)?;
        }
    }
    Ok(crate::plan::host::client::bitmap(columns.cast()).count())
}
pub fn remap_columns(
    expr: *mut sift_abi::PgNode,
    columns: *mut PgBitmapset,
    relid: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let attrs = pg::ast_varattnos(expr, 1)?;
    let result = if columns.is_null() {
        attrs
    } else {
        pg::bms_add_members(columns.cast(), attrs)?
    };
    pg::ast_change_vars(expr, 1, relid, 0)?;
    Ok(result)
}
pub fn sort_group_ref(target: *mut sift_abi::PgNode, index: i64) -> u64 {
    let refs = fd_ptr(target, FD_PATHTARGET_SORTGROUPREFS);
    if refs.is_null() {
        0
    } else {
        arr_rw(refs, 4, index as u64, false, 0)
    }
}
pub(crate) fn grouping_func(
    expr: *mut sift_abi::PgNode,
    reference: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok({
        let gf = pg::make_or_copy(38, core::ptr::null_mut())?;
        let cp = pg::ast_copy(expr)?;
        let args = pg::list1(cp)?;
        let refs = pg::int_list(reference as i32 as i64)?;
        fd_set_ptr(gf, FD_GROUPINGFUNC_ARGS, args);
        fd_set_ptr(gf, FD_GROUPINGFUNC_REFS, refs);
        fd_set(gf, FD_GROUPINGFUNC_LOCATION, (-1i64) as u64);
        gf
    })
}
pub(crate) fn grouped_key(
    grouping: *mut sift_abi::PgNode,
    key: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok({
        let zero = pg::make_const(23, -1, 0, 4, 0, 0, 1)?;
        let h = pg::make_op(96, 16, 0, grouping, zero, 0, 0, 1)?;
        let cp = pg::ast_copy(key)?;
        u2p(crate::plan::bridge::ast_helpers::case_when_impl(
            (h) as usize as u64,
            cp,
        )?)
    })
}
pub(crate) fn copy_base_var(
    var: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok({
        let v = pg::ast_copy(var)?;
        fd_set(v, FD_VAR_VARNO, 1);
        fd_set(v, FD_VAR_VARNOSYN, 1);
        v
    })
}
pub(crate) fn parameter_value(
    param: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok({
        let pt = fd_get(param, FD_PARAM_PARAMTYPE);
        let pm = fd_get(param, FD_PARAM_PARAMTYPMOD);
        let pc = fd_get(param, FD_PARAM_PARAMCOLLID);
        let ti = pg::type_layout(pt as u32)?;
        let (len, bv) = (ti.len, ti.byval != 0);
        let val = if pt == 25 || pt == 1043 || pt == 1042 {
            let ta = pg::text_datum(c"".as_ptr().cast_mut().cast())?;
            ta
        } else if pt == 2950 {
            (pg::alloc_zero(16)?) as usize as u64
        } else if pt == 1700 {
            let na = pg::numeric(0)?;
            na
        } else if !bv {
            return pg::ast_copy(param);
        } else {
            0
        };
        pg::make_const(pt, pm as i64, pc, len, val, 0, u64::from(bv))?
    })
}
pub(crate) fn append_bytes(buf: *mut sift_abi::PgNode, bytes: &[u8]) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_u32(
        appendBinaryStringInfo as *mut sift_abi::PgNode,
        buf,
        bytes.as_ptr().cast_mut().cast(),
        bytes.len() as u64,
    )?;
    Ok(())
}
pub(crate) fn scope_error(
    text: *mut sift_abi::PgNode,
    err: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default().ptrs((text, err));
    op_d(1, 9, ap)?;
    Ok(())
}
