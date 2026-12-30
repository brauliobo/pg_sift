use crate::plan::host::inlines::host_op;
use crate::plan::host::inspect;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod path_properties;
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
    sift_cte_folded_query_cached, sift_cte_planner_replaces, sift_cte_prune_materialized_outputs,
    sift_cte_quals_ec_safe,
};
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_get, fd_set, list_length, list_ptr, pull_vars, read, struct_size,
};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, list_node};
use crate::plan::host::externs::tuplestore_tuple_count;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::copy_string;
use crate::plan::host::pg;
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
pub fn vars_within(
    root: *mut sift_abi::PgNode,
    expr: *mut sift_abi::PgNode,
    relids: *mut PgBitmapset,
) -> Result<bool, SiftError> {
    use crate::plan::host::client::bitmap;
    Ok(bitmap(pg::ast_varnos(expr, root)?.cast()).subset(bitmap(relids)))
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
    for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(vars.cast()) } {
        let var = i_item.cast::<c_void>();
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
pub(crate) fn scope_error(
    text: *mut sift_abi::PgNode,
    err: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default().ptrs((text, err));
    op_d(1, 9, ap)?;
    Ok(())
}
pub fn expression_vars(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pull_vars(expr, PVC_RECURSE_PLACEHOLDERS)
}
pub fn window_vars(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pull_vars(expr, PVC_INCLUDE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS)
}
pub fn param_ids(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (crate::plan::pb::backend::sift_range::pull_paramids(expr.cast()))
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub(crate) fn append_bytes(buf: *mut sift_abi::PgNode, bytes: &[u8]) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            appendBinaryStringInfo(buf.cast(), bytes.as_ptr().cast(), bytes.len() as i32)
        })
    }?;
    Ok(())
}
pub(crate) fn array_column_stats(
    ix: *mut sift_abi::HostIndexOptInfo,
    index: i64,
) -> Result<Option<pg::ApColumnStats>, SiftError> {
    let nc = fd_get(ix.cast(), FD_INDEXOPTINFO_NCOLUMNS);
    let itl = fd_ptr(ix.cast(), FD_INDEXOPTINFO_INDEXTLIST);
    let ik = fd_ptr(ix.cast(), FD_INDEXOPTINFO_INDEXKEYS);
    let ioid = fd_get(ix.cast(), FD_INDEXOPTINFO_INDEXOID);
    if index < 0 || index >= nc as i64 {
        return Ok(None);
    }
    let te = list_ptr(itl.cast(), index).cast::<c_void>();
    let expr = pg::expression_info(read::tle_expr(te).cast())?;
    if pg::type_is_array(expr.ty as u32)? == 0 {
        return Ok(None);
    }
    let att = crate::plan::host::client::arr_rw(ik, 4, index as u64, false, 1) as i64;
    let table = pg::index_relation(ioid, 0)?;
    if table == 0 || att <= 0 {
        return Ok(None);
    }
    let stats = pg::lookup_column_stats(table, att, 0)?;
    Ok((stats.found != 0).then_some(stats))
}
pub(crate) fn relation_indexes(
    oid: u64,
) -> Result<(*mut sift_abi::PgNode, u32, *mut sift_abi::PgNode), SiftError> {
    let rel = pg::table_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let mut ra = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ra, scope_catalog, u = [1], p = [rel], i = [1])?;
    Ok((rel, ra.action as u32, pg::relation_indexes(rel)?))
}
pub(crate) fn not_null_indexes(
    oid: u64,
    att: i64,
) -> Result<(*mut sift_abi::PgNode, bool, *mut sift_abi::PgNode), SiftError> {
    let rel = pg::table_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let valid = att > 0
        && att <= inspect::relation_info(rel).natts as i64
        && inspect::relation_attr(rel, att).flags & 2 != 0
        && pg::lookup_not_null(oid, att)? != 0;
    let indexes = if valid {
        pg::relation_indexes(rel)?
    } else {
        ptr::null_mut()
    };
    Ok((rel, valid, indexes))
}
pub(crate) fn literal_bytes(value: *mut sift_abi::PgNode) -> Result<(*mut u8, u32), SiftError> {
    let ap = pg::packed_bytes(fd_get(value, FD_CONST_CONSTVALUE))?;
    let ln = ap.len as u32;
    let dst = pg::alloc(u64::from(ln.max(1)))?;
    if ln > 0 {
        unsafe {
            sift_pg_base::guard::copy_opt(ap.data.cast::<u8>(), dst.cast::<u8>(), ln as usize)
        };
    }
    Ok((dst.cast(), ln))
}
pub(crate) fn constant_double(value: *mut sift_abi::PgNode) -> Result<(bool, f64), SiftError> {
    let number = pg::finite_double(fd_ptr(value, FD_CONST_CONSTVALUE))?;
    Ok((number.finite != 0, number.value))
}
pub(crate) fn interval_origin(
    stride: *mut sift_abi::PgNode,
    origin: *mut sift_abi::PgNode,
) -> Result<Option<(i32, i32, i64, i64)>, SiftError> {
    let cnl = fd_get(stride, FD_CONST_CONSTISNULL);
    let cty = fd_get(stride, FD_CONST_CONSTTYPE);
    let onl = fd_get(origin, FD_CONST_CONSTISNULL);
    let oty = fd_get(origin, FD_CONST_CONSTTYPE);
    let ov = fd_get(origin, FD_CONST_CONSTVALUE);
    if cnl == 0 && onl == 0 && cty == 1186 && (oty == 1114 || oty == 1184) {
        let interval = inspect::interval(stride);
        Ok(Some((
            interval.month as i32,
            interval.day as i32,
            interval.time as i64,
            ov as i64,
        )))
    } else {
        Ok(None)
    }
}
pub(crate) fn constant_array(
    ac: *mut sift_abi::PgNode,
    expression: Option<*mut sift_abi::PgNode>,
) -> Result<Option<Vec<i64>>, SiftError> {
    if read::const_isnull(ac) != 0 {
        return Ok(None);
    }
    let array = pg::array_info(read::const_value(ac))?;
    let et = array.element;
    if let Some(expr) = expression {
        let ty = pg::expression_info(expr)?.ty;
        if et != ty && !crate::plan::host::inlines::sift_int_pair(ty, et) {
            return Ok(None);
        }
    }
    if !matches!(et, 21 | 23 | 20 | 1082 | 1114 | 1184) {
        return Ok(None);
    }
    let da = crate::plan::host::inlines::array_elements(array.array, et)?;
    let mut values = Vec::with_capacity(da.count as usize);
    for i in 0..da.count as usize {
        if unsafe { *da.nulls.cast::<bool>().add(i) } {
            continue;
        }
        let raw = unsafe { core::ptr::read_unaligned(da.values.cast::<u64>().add(i)) };
        let v: i64 = if et == 21 {
            raw as i16 as i64
        } else if et == 23 || et == 1082 {
            raw as i32 as i64
        } else {
            raw as i64
        };
        values.push(v);
    }
    Ok(Some(values))
}
pub(crate) fn plan_queries(
    raw: *mut sift_abi::PgNode,
    sql: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let qts = unsafe {
        pg_try_call(|| {
            (pg_analyze_and_rewrite_fixedparams(
                raw.cast(),
                sql.cast(),
                core::ptr::null_mut(),
                (0) as i32,
                core::ptr::null_mut(),
            ))
            .cast::<sift_abi::PgNode>()
        })
    }?;
    unsafe {
        pg_try_call(|| pg_plan_queries(qts.cast(), sql.cast(), 2048, core::ptr::null_mut()).cast())
    }
}
pub(crate) fn explain_input(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<[*mut sift_abi::PgNode; 6], SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default().ptrs((fcinfo,));
    let r = op_d(0, 1, ap)?;
    Ok([
        r.query.cast(),
        r.sql.cast(),
        r.statement.cast(),
        r.store.cast(),
        r.descriptor.cast(),
        r.context.cast(),
    ])
}
pub(crate) fn prepared_plan(
    stmt: *mut sift_abi::PgNode,
    sql: *mut sift_abi::PgNode,
) -> Result<([*mut sift_abi::PgNode; 7], i32), SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default().ptrs((stmt, sql));
    let plan = op_d(0, 2, ap)?;
    let [raw, query, stmts, types, params, cached, estate] = [
        plan.query.cast(),
        plan.sql.cast(),
        plan.statement.cast(),
        plan.store.cast(),
        plan.descriptor.cast(),
        plan.context.cast(),
        plan.parameters.cast(),
    ];
    Ok((
        [raw, query, stmts, types, params, cached, estate],
        plan.kind as i32,
    ))
}
pub(crate) fn replan(
    raw: *mut sift_abi::PgNode,
    sql: *mut sift_abi::PgNode,
    types: *mut sift_abi::PgNode,
    params: *mut sift_abi::PgNode,
    count: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = crate::plan::host::operations::ApPlanHooks::default()
        .ptrs((raw, sql, types, params))
        .with_i(&[i64::from(count)]);
    Ok(op_d(0, 0, ap)?.query.cast())
}
pub(crate) fn array_count(value: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
    Ok(pg::array_info(fd_get(value, FD_CONST_CONSTVALUE))?
        .count
        .max(0) as u32)
}
pub(crate) fn constant_text(
    value: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::text_cstring(fd_get(value, FD_CONST_CONSTVALUE))
}
pub(crate) fn release_plan(
    cached: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    op_d(
        0,
        3,
        crate::plan::host::operations::ApPlanHooks::default().ptrs((cached, estate)),
    )?;
    Ok(())
}
