use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::inlines::host_op;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::pb::backend::run::*;
use core::ffi::c_void;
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
pub(crate) fn relation_indexes(oid: u64) -> Result<(*mut c_void, u32, *mut c_void), SiftError> {
    let rel = pg::table_open(oid, 1)?;
    let mut ra = SiftApArgs::default();
    host_op!(ra, scope_catalog, u = [1], p = [rel], i = [1])?;
    Ok((rel, ra.u[0] as u32, pg::relation_indexes(rel)?))
}
pub(crate) fn not_null_indexes(
    oid: u64,
    att: i64,
) -> Result<(*mut c_void, bool, *mut c_void), SiftError> {
    let rel = pg::table_open(oid, 1)?;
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
pub(crate) fn literal_bytes(value: *mut c_void) -> Result<(*mut u8, u32), SiftError> {
    let ap = pg::packed_bytes(fd_get(value, FD_CONST_CONSTVALUE))?;
    let ln = ap.len as u32;
    let dst = pg::alloc(u64::from(ln.max(1)))?;
    if ln > 0 {
        unsafe { ptr::copy_nonoverlapping(ap.data.cast::<u8>(), dst.cast::<u8>(), ln as usize) };
    }
    Ok((dst.cast(), ln))
}
pub(crate) fn constant_double(value: *mut c_void) -> Result<(bool, f64), SiftError> {
    let number = pg::finite_double(u2p(fd_get(value, FD_CONST_CONSTVALUE)))?;
    Ok((number.finite != 0, number.value))
}
pub(crate) fn array_count(value: *mut c_void) -> Result<u32, SiftError> {
    Ok(pg::array_info(fd_get(value, FD_CONST_CONSTVALUE))?
        .count
        .max(0) as u32)
}
pub(crate) fn constant_text(value: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg::text_cstring(fd_get(value, FD_CONST_CONSTVALUE))
}
pub(crate) fn interval_origin(
    stride: *mut c_void,
    origin: *mut c_void,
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
    ac: *mut c_void,
    expression: Option<*mut c_void>,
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
        let raw = unsafe { *da.values.cast::<u64>().add(i) };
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
pub(crate) fn plan_queries(raw: *mut c_void, sql: *mut c_void) -> Result<*mut c_void, SiftError> {
    let qts = invoke::ptr_ptr_ptr_ptr_int_ptr(
        pg_analyze_and_rewrite_fixedparams as *mut c_void,
        raw,
        sql,
        core::ptr::null_mut(),
        0,
        core::ptr::null_mut(),
    )?;
    Ok(u2p(invoke::hybrid_plan(
        pg_plan_queries as *mut c_void,
        qts,
        sql,
        2048,
        core::ptr::null_mut(),
    )?))
}
pub(crate) fn explain_input(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<[*mut c_void; 6], SiftError> {
    let ap = SiftApArgs::default().ptrs((fcinfo,));
    let [raw, sql, stmt, store, desc, context, ..] = op_d(0, 1, ap)?.p;
    Ok([raw, sql, stmt, store, desc, context])
}
pub(crate) fn prepared_plan(
    stmt: *mut c_void,
    sql: *mut c_void,
) -> Result<([*mut c_void; 7], i32), SiftError> {
    let ap = SiftApArgs::default().ptrs((stmt, sql));
    let plan = op_d(0, 2, ap)?;
    let [raw, query, stmts, types, params, cached, estate, ..] = plan.p;
    Ok((
        [raw, query, stmts, types, params, cached, estate],
        plan.i[0] as i32,
    ))
}
pub(crate) fn release_plan(
    cached: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    op_d(0, 3, SiftApArgs::default().ptrs((cached, estate)))?;
    Ok(())
}
pub(crate) fn replan(
    raw: *mut c_void,
    sql: *mut c_void,
    types: *mut c_void,
    params: *mut c_void,
    count: i32,
) -> Result<*mut c_void, SiftError> {
    let ap = SiftApArgs::default()
        .ptrs((raw, sql, types, params))
        .with_i(&[i64::from(count)]);
    Ok(op_d(0, 0, ap)?.p[0])
}
