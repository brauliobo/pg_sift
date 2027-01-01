use crate::pg::{NodeOpt, PlanIndexOpt};
use crate::plan::host::inlines::host_op;
use crate::plan::host::{inspect, pg};
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::{exprs, pg_try_call};
#[cfg(feature = "host-pg")]
pub mod memos;
#[cfg(feature = "host-pg")]
pub mod path_properties;
use crate::abi::consts::{PVC_INCLUDE_WINDOWFUNCS, PVC_RECURSE_PLACEHOLDERS};
use crate::hooks::sift_api_check_desc;
use crate::hooks::{
    cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context, rel_secured, score_exprs,
    sift_cache_register, sift_stats_refusal, sift_xact_touch,
};
use crate::pg::externs::appendBinaryStringInfo;
use crate::plan::cte::exports::{
    sift_agg_inline_laterals, sift_agg_inline_mappings, sift_agg_place_dimension_unnests,
    sift_cte_prune_materialized_outputs,
};
use crate::plan::host::client::{arr_rw, fd_get, fd_set, list_ptr, read};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::externs::tuplestore_tuple_count;
use crate::plan::host::fields::*;
use crate::plan::ir::extract_grain::sift_agg_distinct_semi_scope;
use crate::plan::order::latest::{first_value_distinct_impl, window_cut_impl};
use crate::plan::pb::backend::u2p;
use crate::plan::pb::{Expr, PlannerCallback};
use crate::plan::rewrites::flat::sift_agg_flat_decorrelate;
use crate::plan::scope::route_plan::sift_plan_extra_children;
use crate::plan::tail::key_push::sift_agg_mark_join_unnest;
use crate::plan::tail::key_push_filter::sift_agg_key_push;
use crate::plan::tail::lateral_arms::sift_agg_lateral_union;
use crate::plan::tail::lateral_union::sift_agg_left_join_partials;
use crate::plan::tail::placeholder::{sift_agg_cte_lineage_rewrite, sift_agg_union_partials};
use crate::plan::tail::rows_out::sift_agg_having_filter_push;
use crate::plan::tail::topk_hooks::{sift_agg_distinct_key_presence, sift_agg_invert_parents};
use crate::plan::unnest::exists::inits::exists_lookup_rewrite_impl;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{InitMaterializedSRF, compute_parallel_worker, sift_scope_am_pairs};
use sift_pg_base::host_result;
use sift_pg_col::scope_options::{ScopeDecl, ScopeRelDecl};
use sift_pg_sys::pg::{self as sys, get_rel_name};
unsafe extern "C" {
    pub fn sift_col_options_scope(rel: *mut c_void) -> *const core::ffi::c_char;
    pub fn pg_analyze_and_rewrite_fixedparams(
        raw: *mut c_void,
        sql: *const c_void,
        ptypes: *const c_void,
        n: c_int,
        qe: *mut c_void,
    ) -> *mut c_void;
    pub fn pg_plan_queries(qts: *mut c_void, sql: *const c_void, copts: c_int, pms: *mut c_void) -> *mut c_void;
    pub fn ExecCheckPermissions(rt: *mut c_void, pi: *mut c_void, erep: bool) -> bool;
    fn sift_ap_scope_option_error(option: *const c_char, problem: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_explain_parse(
        fcinfo: *mut c_void,
        raw: &mut *mut c_void,
        sql: &mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ap_explain_prepared(
        execute: *const c_void,
        sql: *const c_void,
        out: &mut [*mut PgNode; 7],
        nparams: &mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ap_replan(
        raw: *mut c_void,
        sql: *mut c_void,
        types: *mut c_void,
        ntypes: c_int,
        params: *mut c_void,
        out: &mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ap_release_plan(cached: *mut c_void, estate: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
}
pub fn fill_scope_rel(dst: *mut sift_abi::PgNode, v: &ScopeRelDecl) -> Result<(), SiftError> {
    use sift_pg_base::pg::gateway::pstrdup_checked;
    let optional = |s: Option<&str>| {
        s.map(pstrdup_checked).transpose().map(|p| p.unwrap_or(ptr::null_mut()).cast::<sift_abi::PgNode>())
    };
    fd_set_ptr(dst, FD_SIFTSCOPEREL_SCHEMA, optional(v.schema.as_deref())?);
    fd_set_ptr(dst, FD_SIFTSCOPEREL_NAME, pstrdup_checked(&v.name)?.cast::<sift_abi::PgNode>());
    fd_set_ptr(dst, FD_SIFTSCOPEREL_A, pstrdup_checked(&v.col_a)?.cast::<sift_abi::PgNode>());
    fd_set_ptr(dst, FD_SIFTSCOPEREL_B, pstrdup_checked(&v.col_b)?.cast::<sift_abi::PgNode>());
    fd_set_ptr(dst, FD_SIFTSCOPEREL_INDEX_NAME, optional(v.index_name.as_deref())?);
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
            let callback = &mut *ctx.cast::<PlannerCallback<'_, '_, bool>>();
            stop = (callback.visit)(PgRef::from_raw(node.cast()))?;
            Ok(())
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
        let mut out = None;
        let rc = crate::guard::run_ffi(err, || {
            let callback = &mut *ctx.cast::<PlannerCallback<'_, '_, Expr<'_>>>();
            out = (callback.visit)(PgRef::from_raw(node.cast()))?;
            Ok(())
        });
        if rc != SiftStatus::Ok {
            *st = rc;
            return node;
        }
        out.as_ptr().cast()
    }
}
pub fn array_column_count(expr: NodeOpt<'_>) -> Result<u64, SiftError> {
    let vars = crate::plan::host::pg::ast_var_clause(expr.as_ptr(), i64::from(0))?;
    let mut columns = ptr::null_mut();
    let low = i64::from(crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT);
    for i_item in crate::plan::host::client::list_ptrs((vars).cast()) {
        let var = i_item.cast::<c_void>();
        if pg::type_is_array(read::var_type(var) as u32)? != 0 {
            columns = pg::bms_add_member(columns, read::var_attno(var) as i64 - low)?;
        }
    }
    Ok(crate::plan::host::client::bitmap(columns.cast()).count())
}
pub fn remap_columns<'a>(expr: Expr<'_>, columns: PgSet<'a>, relid: u64) -> Result<PgSet<'a>, SiftError> {
    let raw = expr.as_ptr().cast();
    let attrs = pg::ast_varattnos(raw, 1)?;
    let result = if columns.is_empty() { attrs } else { pg::bms_add_members(columns.as_ptr().cast(), attrs)? };
    pg::ast_change_vars(raw, 1, relid, 0)?;
    // SAFETY: the set is new, and lives with the set it was added to.
    Ok(unsafe { PgSet::from_raw(result.cast()) })
}
pub fn sort_group_ref(target: Option<PgRef<'_, sys::PathTarget>>, index: i64) -> u64 {
    let refs = fd_ptr(target.as_ptr().cast(), FD_PATHTARGET_SORTGROUPREFS);
    if refs.is_null() { 0 } else { arr_rw(refs, 4, index as u64, false, 0) }
}
pub(crate) fn grouping_func<'a>(expr: NodeOpt<'a>, reference: u32) -> Result<Expr<'a>, SiftError> {
    let call = {
        let gf = pg::make_or_copy(38, core::ptr::null_mut())?;
        let cp = pg::ast_copy(expr.as_ptr())?;
        let args = pg::list1(cp)?;
        let refs = pg::int_list(reference as i32 as i64)?;
        fd_set_ptr(gf, FD_GROUPINGFUNC_ARGS, args);
        fd_set_ptr(gf, FD_GROUPINGFUNC_REFS, refs);
        fd_set(gf, FD_GROUPINGFUNC_LOCATION, (-1i64) as u64);
        gf
    };
    // SAFETY: the new call lives in the planner context, as the expression it groups.
    Ok(unsafe { PgRef::from_raw(call.cast()) })
}
pub(crate) fn grouped_key<'a>(grouping: Expr<'a>, key: Expr<'a>) -> Result<Expr<'a>, SiftError> {
    let keyed: *mut PgNode = {
        let zero = pg::make_const(23, -1, 0, 4, 0, 0, 1)?;
        let h = pg::make_op(96, 16, 0, grouping.as_ptr().cast(), zero, 0, 0, 1)?;
        let cp = pg::ast_copy(key.as_ptr().cast())?;
        u2p(crate::plan::bridge::ast_helpers::case_when_impl((h) as usize as u64, cp)?)
    };
    // SAFETY: the new expression lives in the planner context, as its parts.
    Ok(unsafe { PgRef::from_raw(keyed.cast()) })
}
pub(crate) fn parameter_value<'a>(param: PgRef<'a, sys::Param>) -> Result<Expr<'a>, SiftError> {
    let made = {
        let (pt, pm, pc) = (u64::from(param.paramtype()), param.paramtypmod(), u64::from(param.paramcollid()));
        let ti = pg::type_layout(pt as u32)?;
        let (len, bv) = (ti.len, ti.byval != 0);
        let val = if pt == 25 || pt == 1043 || pt == 1042 {
            let ta = pg::text_datum(c"".as_ptr() as *mut PgNode)?;
            ta
        } else if pt == 2950 {
            (pg::alloc_zero(16)?) as usize as u64
        } else if pt == 1700 {
            let na = pg::numeric(0)?;
            na
        } else if !bv {
            return exprs::copy(param.node()).map(Some);
        } else {
            0
        };
        pg::make_const(pt, pm as i64, pc, len, val, 0, u64::from(bv))?
    };
    // SAFETY: the new constant lives with the expression it replaces.
    Ok(unsafe { PgRef::from_raw(made.cast()) })
}
/// Raises that the scope option `option` is wrong.
pub(crate) fn scope_error(option: &core::ffi::CStr, problem: &core::ffi::CStr) -> Result<(), SiftError> {
    // SAFETY: both texts are strings.
    unsafe { host_result!(sift_ap_scope_option_error(option.as_ptr(), problem.as_ptr())) }
}
/// The variables and window calls of the expressions, as a new list.
pub(crate) fn window_vars<'a>(expr: PgListRef<'a, sys::Node>) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let flags = i64::from(PVC_INCLUDE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
    let vars = pg::ast_var_clause(expr.as_ptr().cast(), flags)?;
    // SAFETY: the list is new, and lives with the expressions it was read from.
    Ok(unsafe { PgListRef::from_raw(vars.cast()) })
}
pub(crate) fn append_bytes(buf: PgRef<'_, sift_pg_sys::pg::StringInfoData>, bytes: &[u8]) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| appendBinaryStringInfo(buf.as_ptr().cast(), bytes.as_ptr().cast(), bytes.len() as i32)) }?;
    Ok(())
}
pub(crate) fn has_params(expr: Expr<'_>) -> Result<bool, SiftError> {
    let raw = expr.as_ptr().cast();
    Ok(unsafe { pg_try_call(|| !crate::plan::pb::backend::sift_range::pull_paramids(raw).is_null()) }?)
}
pub(crate) fn array_column_stats(ix: PlanIndexOpt<'_>, index: i64) -> Result<Option<pg::ApColumnStats>, SiftError> {
    let nc = fd_get(ix.as_ptr().cast(), FD_INDEXOPTINFO_NCOLUMNS);
    let itl = fd_ptr(ix.as_ptr().cast(), FD_INDEXOPTINFO_INDEXTLIST);
    let ik = fd_ptr(ix.as_ptr().cast(), FD_INDEXOPTINFO_INDEXKEYS);
    let ioid = fd_get(ix.as_ptr().cast(), FD_INDEXOPTINFO_INDEXOID);
    if index < 0 || index >= nc as i64 {
        return Ok(None);
    }
    let te = list_ptr(itl.cast(), index).cast::<c_void>();
    let expr = pg::expression_info(read::tle_expr(crate::pg::planner_node(&te.cast())).cast())?;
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
pub(crate) fn relation_indexes(oid: u64) -> Result<(*mut PgNode, u32, *mut PgNode), SiftError> {
    let rel = pg::table_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let mut ra = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ra, scope_catalog, u = [1], p = [rel], i = [1])?;
    Ok((rel, ra.action as u32, pg::relation_indexes(rel)?))
}
pub(crate) fn not_null_indexes(oid: u64, att: i64) -> Result<(*mut PgNode, bool, *mut PgNode), SiftError> {
    let rel = pg::table_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let valid = att > 0
        && att <= inspect::relation_info(rel).natts as i64
        && inspect::relation_attr(rel, att).flags & 2 != 0
        && pg::lookup_not_null(oid, att)? != 0;
    let indexes = if valid { pg::relation_indexes(rel)? } else { ptr::null_mut() };
    Ok((rel, valid, indexes))
}
pub(crate) fn literal_bytes<'a>(
    cx: sift_pg_base::pg::McxtRef<'a>,
    value: PgRef<'_, sys::Const>,
) -> Result<&'a [u8], SiftError> {
    use sift_pg_base::pg::McxtOps as _;
    let ap = pg::packed_bytes(value.constvalue() as u64)?;
    let bytes = unsafe { crate::guard::opt_slice(ap.data.cast::<u8>(), ap.len as usize) };
    Ok(cx.alloc_slice(bytes)?)
}
pub(crate) fn constant_double(value: PgRef<'_, sys::Const>) -> Result<(bool, f64), SiftError> {
    let number = pg::finite_double(value.constvalue() as *mut PgNode)?;
    Ok((number.finite != 0, number.value))
}
pub(crate) fn interval_origin(
    stride: PgRef<'_, sys::Const>,
    origin: PgRef<'_, sys::Const>,
) -> Result<Option<(i32, i32, i64, i64)>, SiftError> {
    let (cnl, cty) = (stride.constisnull(), stride.consttype());
    let (onl, oty) = (origin.constisnull(), origin.consttype());
    let ov = origin.constvalue() as u64;
    if !cnl && !onl && cty == 1186 && (oty == 1114 || oty == 1184) {
        let interval = inspect::interval(stride.as_ptr().cast());
        Ok(Some((interval.month as i32, interval.day as i32, interval.time as i64, ov as i64)))
    } else {
        Ok(None)
    }
}
pub(crate) fn constant_array(ac: PgRef<'_, sys::Const>, expression: Expr<'_>) -> Result<Option<Vec<i64>>, SiftError> {
    if ac.constisnull() {
        return Ok(None);
    }
    let array = pg::array_info(ac.constvalue() as u64)?;
    let et = array.element;
    if let Some(expr) = expression {
        let ty = pg::expression_info(expr.as_ptr().cast())?.ty;
        if et != ty && !crate::plan::host::inlines::sift_int_pair(ty, et) {
            return Ok(None);
        }
    }
    if !matches!(et, 21 | 23 | 20 | 1082 | 1114 | 1184) {
        return Ok(None);
    }
    let (da, items, nulls) = unsafe {
        let da = sift_pg_base::pg::planner::deconstruct(sift_pg_base::pg::planner::live(array.array)?)?;
        let n = da.count as usize;
        let values = crate::guard::opt_slice(da.values, n);
        let nulls = crate::guard::opt_slice(da.nulls, n);
        (da, values, nulls)
    };
    let mut values = Vec::with_capacity(da.count as usize);
    for (&raw, &null) in items.iter().zip(nulls) {
        if null {
            continue;
        }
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
pub(crate) struct ExplainInput<'a> {
    pub raw: PgRef<'a, sys::RawStmt>,
    pub query: &'a core::ffi::CStr,
    pub stmt: PgRef<'a, sys::Node>,
    pub rows: path_properties::ResultRows<'a>,
    pub context: sift_pg_base::pg::McxtRef<'a>,
}
pub(crate) struct ExplainPlan<'a> {
    pub raw: Option<PgRef<'a, sys::RawStmt>>,
    pub sql: Option<&'a core::ffi::CStr>,
    pub statements: PgListRef<'a, sys::Node>,
    pub types: &'a [u32],
    pub params: Option<PgRef<'a, sys::ParamListInfoData>>,
}
pub(crate) fn plan_queries(
    input: &ExplainInput<'_>,
    visit: impl FnOnce(ExplainPlan<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let sql = input.query.as_ptr();
    let raw = crate::plan::pb::pg_copy_ref(Some(input.raw))?;
    let statements = unsafe {
        PgListRef::from_raw(pg_try_call(|| {
            let queries = pg_analyze_and_rewrite_fixedparams(
                input.raw.as_ptr().cast(),
                sql.cast(),
                ptr::null(),
                0,
                ptr::null_mut(),
            );
            pg_plan_queries(queries, sql.cast(), 2048, ptr::null_mut()).cast()
        })?)
    };
    visit(ExplainPlan { raw, sql: Some(input.query), statements, types: &[], params: None })
}
fn start_result(
    fcinfo: &sift_abi::HostCallInfo,
    columns: impl FnOnce(u64) -> (&'static [u32], i32),
) -> Result<path_properties::ResultRows<'_>, SiftError> {
    let call = ptr::from_ref(fcinfo).cast_mut().cast::<PgNode>();
    let info = field_pointer(call.cast_const(), FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO);
    // SAFETY: the live set-returning call owns the initialized store and descriptor.
    unsafe {
        pg_try_call(|| {
            InitMaterializedSRF(call.cast(), 0);
            let desc = fd_ptr(info, FD_RETURNSETINFO_SETDESC);
            let (types, min) = columns(fd_get(desc, FD_TUPLEDESCDATA_NATTS));
            sift_api_check_desc(desc.cast(), types.as_ptr().cast_mut(), min, types.len() as i32);
            Ok(path_properties::ResultRows {
                store: sift_pg_base::pg::planner::live(fd_ptr(info, FD_RETURNSETINFO_SETRESULT))?,
                desc: sift_pg_base::pg::planner::live(desc)?,
            })
        })?
    }
}
/// Parses the statement that `sift.explain_why` was given and starts its result: the raw statement, its text, its
/// node, the tuplestore and its descriptor, and the current memory.
pub(crate) fn explain_input(fcinfo: &sift_abi::HostCallInfo) -> Result<ExplainInput<'_>, SiftError> {
    let call = core::ptr::from_ref(fcinfo).cast_mut().cast::<PgNode>();
    let (mut raw, mut sql) = (core::ptr::null_mut::<c_void>(), core::ptr::null_mut::<c_void>());
    // SAFETY: `fcinfo` is the live call of the function.
    unsafe { host_result!(sift_ap_explain_parse(call.cast(), &mut raw, &mut sql)) }?;
    let stmt = field_pointer(raw.cast_const().cast::<PgNode>(), FD_RAWSTMT_STMT);
    let rows = start_result(fcinfo, |n| {
        let types: &[u32] = match n {
            6 => &[25, 16, 25, 25, 701, 701],
            7 => &[25, 16, 25, 25, 25, 701, 701],
            _ => &[25, 16, 25, 25, 25, 701, 701, 25],
        };
        (types, types.len() as i32)
    })?;
    let context = crate::plan::host::snapshot::planner_settings().current_context;
    unsafe {
        Ok(ExplainInput {
            raw: sift_pg_base::pg::planner::live(raw)?,
            query: core::ffi::CStr::from_ptr(sift_pg_base::pg::planner::live::<c_char, _>(sql)?.as_ptr()),
            stmt: sift_pg_base::pg::planner::live(stmt)?,
            rows,
            context: sift_pg_base::pg::context(context.cast()),
        })
    }
}
pub(crate) fn prepared_plan(
    input: &ExplainInput<'_>,
    visit: impl FnOnce(ExplainPlan<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let (mut plan, mut nparams) = ([core::ptr::null_mut::<PgNode>(); 7], 0i64);
    unsafe {
        host_result!(sift_ap_explain_prepared(
            input.stmt.as_ptr().cast(),
            input.query.as_ptr().cast(),
            &mut plan,
            &mut nparams
        ))
    }?;
    let [raw, sql, statements, types, params, cached, estate] = plan;
    let result = unsafe {
        visit(ExplainPlan {
            raw: PgRef::from_raw(raw.cast()),
            sql: (!sql.is_null()).then(|| core::ffi::CStr::from_ptr(sql.cast())),
            statements: PgListRef::from_raw(statements.cast()),
            types: crate::guard::opt_slice(types.cast(), nparams as usize),
            params: PgRef::from_raw(params.cast()),
        })
    };
    result.and(unsafe { host_result!(sift_ap_release_plan(cached.cast(), estate.cast())) })
}
pub(crate) fn replan<'a>(input: &ExplainPlan<'a>) -> Result<Option<PgRef<'a, sys::PlannedStmt>>, SiftError> {
    let sql = input.sql.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut());
    let mut plan = ptr::null_mut::<c_void>();
    unsafe {
        host_result!(sift_ap_replan(
            input.raw.as_ptr().cast(),
            sql.cast(),
            input.types.as_ptr().cast_mut().cast(),
            input.types.len() as i32,
            input.params.as_ptr().cast(),
            &mut plan
        ))
    }?;
    Ok(unsafe { PgRef::from_raw(plan.cast()) })
}
pub(crate) fn array_count(value: PgRef<'_, sys::Const>) -> Result<u32, SiftError> {
    Ok(pg::array_info(value.constvalue() as u64)?.count.max(0) as u32)
}
pub(crate) fn constant_text<'a>(value: PgRef<'a, sys::Const>) -> Result<&'a str, SiftError> {
    let text = pg::text_to_cstring(value.constvalue() as u64)?;
    // SAFETY: the new string ends in NUL and lives in the planner context, as the constant.
    Ok(unsafe { sift_pg_base::guard::cstr_or_empty(text.cast()) })
}
