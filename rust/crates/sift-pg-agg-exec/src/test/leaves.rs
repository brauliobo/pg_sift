use crate::guard::call_host;
use crate::test::pg::TestResult;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::handles::{
    HeapTupleData, ParallelContext, RangeTblEntry, ReturnSetInfo, SiftAggExplainStats,
    SiftAggGroup, SiftAggInput, SiftAggSpec, SiftAggVexpr, SiftCostInputs, SiftParCoord,
    SiftStoreOps, SiftVexprCtx, SiftVexprIn, SiftVexprOut, SiftVexprProg, ZoneOff,
};
use sift_abi::{
    HostCallInfo, HostMemCtx, HostPlannerInfo, HostRelOptInfo, PgExecutorState, PgTupleDesc,
    SiftErrBuf, SiftStatus,
};
use sift_pg_base::pg::pg_try_call;

sift_pg_base::pg_extern! {
    pub(super) fn sift_check_arg(fc: *mut HostCallInfo, index: i32, count: *mut i32, isnull: *mut bool, value: *mut u64) -> SiftStatus;
    fn sift_check_rows_scanned(coord: *mut SiftParCoord, count: u64) -> SiftStatus;
    fn sift_check_groups_out(coord: *mut SiftParCoord, count: u64) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_check_cstring(value: u64, result: *mut *mut c_char);
    pub(super) fn sift_check_unpack(value: u64, element: i32, values: *mut *mut u64, nulls: *mut *mut bool, count: *mut i32);
    pub(super) fn sift_check_srf(fc: *mut HostCallInfo, result: *mut *mut ReturnSetInfo);
    pub(super) fn sift_check_put(set: *mut ReturnSetInfo, values: *mut u64, nulls: *mut bool);
    pub(super) fn sift_check_record(fc: *mut HostCallInfo, values: *mut u64, nulls: *mut bool, result: *mut u64);
    pub(super) fn sift_check_array(values: *mut u64, nulls: *mut bool, count: i32, oid: i32, result: *mut u64);
    pub(super) fn sift_check_numeric(value: u64, result: *mut *mut c_char);
    pub(super) fn sift_check_timestamp(value: u64, result: *mut *mut c_char);
    pub(super) fn sift_check_timestamptz(value: u64, result: *mut *mut c_char);
    pub(super) fn sift_check_float(value: f64, result: *mut *mut c_char);
    pub(super) fn sift_check_output(oid: i32, value: u64, result: *mut *mut c_char);
    pub(super) fn sift_check_exists(value: u64, str: *mut c_char, result: *mut bool);
    fn sift_check_divide(value: i64, scale: i32, result: *mut u64);
    fn sift_check_output_info(oid: i32, result: *mut u64);
    #[link_name = "sift_pg_check_interrupts"]
    pub(super) fn sift_check_interrupt();
    pub(super) fn sift_check_error(code: i32, message: *mut c_char);
    fn sift_check_zone(result: *mut *mut ZoneOff);
    fn sift_check_explain(verbose: bool, json: bool, stats: *mut SiftAggExplainStats, count: i32, result: *mut *mut c_char);
    fn sift_check_workers(input: *mut SiftCostInputs, rows: f64, parallel: bool, force: bool, max_workers: i32, workers: *mut i32, startup: *mut f64, total: *mut f64);
    fn sift_check_group(spec: *mut SiftAggSpec, result: *mut *mut SiftAggGroup);
    fn sift_check_eval(prog: *mut SiftVexprProg, input: *mut SiftVexprIn, mask: *mut u64, count: i32, out: *mut SiftVexprOut, result: *mut *mut SiftVexprCtx);
    fn sift_check_free(ctx: *mut SiftVexprCtx);
    fn sift_check_launch(workers: i32, coord_size: u64, bytes: u64, chunks: u64, parts: i64, batch: i64, data: *mut u8, context: *mut *mut ParallelContext, shared: *mut *mut c_void, queues: *mut *mut c_void, launched: *mut i32);
    fn sift_check_finish(ctx: *mut ParallelContext, coord: *mut SiftParCoord, rows: *mut u64, groups: *mut u64, chunks: *mut u64, parts: *mut i64, spills: *mut i64);
    fn sift_check_attach(seg: *mut c_void, toc: *mut c_void, coord: *mut *mut SiftParCoord, data: *mut *mut c_void, queue: *mut u64);
    fn sift_check_detach(queue: u64);
    fn sift_check_drain(queues: *mut c_void, workers: i32, consume: *mut c_void, ctx: *mut c_void);
    fn sift_check_store(oid: u64, table: bool, result: *mut *mut SiftStoreOps);
    fn sift_check_input(oid: u64, table: bool, input: *mut SiftAggInput);
    fn sift_check_estate(result: *mut *mut PgExecutorState, old: *mut *mut HostMemCtx);
    fn sift_check_qual(oid: u64, value: i64, att: i32, input: *mut SiftAggInput, expr: *mut SiftAggVexpr, result: *mut bool);
    fn sift_check_bind(input: *mut SiftAggInput, es: *mut PgExecutorState);
    fn sift_check_connect();
    fn sift_check_disconnect();
    fn sift_check_hooks(remove: bool);
    fn sift_check_restore();
    fn sift_check_execute(sql: *mut c_char, rows: *mut u64, cols: *mut i32);
    fn sift_check_value(row: u64, col: i32, result: *mut *mut c_char);
    fn sift_check_rls(sql: *mut c_char, result: *mut bool);
    fn sift_check_rows(oid: u64, ctx: *mut HostMemCtx, es: *mut PgExecutorState, atts: *mut i16, desc: *mut *mut PgTupleDesc, count: *mut i32, result: *mut *mut HeapTupleData, length: *mut u64);
    fn sift_check_attribute(tuple: *mut HeapTupleData, att: i32, desc: *mut PgTupleDesc, isnull: *mut bool, value: *mut u64);
    fn sift_check_filter(oid: u64, sql: *mut c_char, value: u64, isnull: bool, input: *mut SiftAggInput, expr: *mut SiftAggVexpr, att: *mut i32, ok: *mut bool);
    fn sift_check_upper(mask: i32, root: *mut HostPlannerInfo, stage: i64, input: *mut HostRelOptInfo, output: *mut HostRelOptInfo, extra: *mut c_void);
    fn sift_check_rel(mask: i32, root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, rte: *mut RangeTblEntry, id: u64, preds: *mut i64, rest: *mut i64, before: *mut f64, after: *mut f64, ok: *mut bool, found: *mut bool);
    fn sift_check_guards(result: *mut i32);
}

pub(super) fn check_divide(value: i64, scale: i32) -> TestResult<u64> {
    let mut out = 0u64;
    call_host(|err| unsafe { sift_check_divide(value, scale, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_output_info(oid: i32) -> TestResult<u32> {
    let mut out = 0u64;
    call_host(|err| unsafe { sift_check_output_info(oid, &mut out, err) })?;
    Ok(out as u32)
}
pub(super) fn check_mcxt_create() -> TestResult<*mut HostMemCtx> {
    let mut ctx = ptr::null_mut();
    call_host(|err| unsafe {
        sift_pg_base::pg::externs::sift_host_pg_mcxt_create_small(
            sift_pg_base::pg::mcxt_current(),
            c"sift test ctx".as_ptr(),
            &mut ctx,
            err,
        )
    })?;
    Ok(ctx)
}
pub(super) fn check_mcxt_delete(ctx: *mut HostMemCtx) -> TestResult<()> {
    call_host(|err| unsafe { sift_pg_base::pg::externs::sift_host_pg_mcxt_delete(ctx, err) })
}
pub(super) fn check_zone() -> TestResult<*mut ZoneOff> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_zone(&mut out, err) })?;
    Ok(out)
}
pub(super) fn check_explain(
    verbose: bool,
    json: bool,
    stats: *mut SiftAggExplainStats,
    workers: i32,
) -> TestResult<String> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_explain(verbose, json, stats, workers, &mut out, err) })?;
    Ok(unsafe { sift_pg_base::cstr::cstr_lossy(out).into_owned() })
}
pub(super) fn check_workers(
    input: *mut SiftCostInputs,
    rows: f64,
    parallel: bool,
    force: bool,
    max_workers: i32,
) -> TestResult<(i32, f64, f64)> {
    let (mut workers, mut startup, mut total) = (0i32, 0.0f64, 0.0f64);
    call_host(|err| unsafe {
        sift_check_workers(
            input,
            rows,
            parallel,
            force,
            max_workers,
            &mut workers,
            &mut startup,
            &mut total,
            err,
        )
    })?;
    Ok((workers, startup, total))
}
pub(super) fn check_group(spec: *mut SiftAggSpec) -> TestResult<*mut SiftAggGroup> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_group(spec, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_eval(
    prog: *mut SiftVexprProg,
    input: *mut SiftVexprIn,
    mask: *mut u64,
    count: i32,
    out: *mut SiftVexprOut,
) -> TestResult<*mut SiftVexprCtx> {
    let mut ctx = ptr::null_mut();
    call_host(|err| unsafe { sift_check_eval(prog, input, mask, count, out, &mut ctx, err) })?;
    Ok(ctx)
}
pub(super) fn check_free(ctx: *mut SiftVexprCtx) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_free(ctx, err) })
}
pub(super) fn check_launch(
    workers: i32,
    coord_size: u64,
    bytes: u64,
    chunks: u64,
    parts: i64,
    batch: i64,
    data: *mut u8,
) -> TestResult<(*mut ParallelContext, *mut SiftParCoord, *mut c_void, i32)> {
    let (mut ctx, mut shared, mut queues, mut launched) =
        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0i32);
    call_host(|err| unsafe {
        sift_check_launch(
            workers,
            coord_size,
            bytes,
            chunks,
            parts,
            batch,
            data,
            &mut ctx,
            &mut shared,
            &mut queues,
            &mut launched,
            err,
        )
    })?;
    Ok((ctx, shared.cast(), queues, launched))
}
pub(super) fn check_finish(
    ctx: *mut ParallelContext,
    coord: *mut SiftParCoord,
) -> TestResult<(u64, u64, u64, i64, i64)> {
    let (mut rows, mut groups, mut chunks, mut parts, mut spills) = (0, 0, 0, 0, 0);
    call_host(|err| unsafe {
        sift_check_finish(
            ctx,
            coord,
            &mut rows,
            &mut groups,
            &mut chunks,
            &mut parts,
            &mut spills,
            err,
        )
    })?;
    Ok((rows, groups, chunks, parts, spills))
}
pub(super) fn check_attach(
    seg: *mut c_void,
    toc: *mut c_void,
) -> TestResult<(*mut SiftParCoord, *mut c_void, u64)> {
    let (mut coord, mut data, mut queue) = (ptr::null_mut(), ptr::null_mut(), 0u64);
    call_host(|err| unsafe {
        sift_check_attach(seg, toc, &mut coord, &mut data, &mut queue, err)
    })?;
    Ok((coord, data, queue))
}
pub(super) fn check_detach(queue: u64) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_detach(queue, err) })
}
pub(super) fn check_drain(
    queues: *mut c_void,
    workers: i32,
    consume: *mut c_void,
    ctx: *mut c_void,
) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_drain(queues, workers, consume, ctx, err) })
}
pub(super) fn check_rows_scanned(coord: *mut SiftParCoord, count: u64) {
    let _ = unsafe { sift_check_rows_scanned(coord, count) };
}
pub(super) fn check_groups_out(coord: *mut SiftParCoord, count: u64) {
    let _ = unsafe { sift_check_groups_out(coord, count) };
}
pub(super) fn check_store(oid: u32, table: bool) -> TestResult<*mut SiftStoreOps> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_store(u64::from(oid), table, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_input(oid: u32, table: bool, input: *mut SiftAggInput) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_input(u64::from(oid), table, input, err) })
}
pub(super) fn check_estate() -> TestResult<(*mut PgExecutorState, *mut HostMemCtx)> {
    let (mut es, mut old) = (ptr::null_mut(), ptr::null_mut());
    call_host(|err| unsafe { sift_check_estate(&mut es, &mut old, err) })?;
    Ok((es, old))
}
pub(super) fn check_free_estate(es: *mut PgExecutorState) -> TestResult<()> {
    unsafe { pg_try_call(|| sift_pg_base::pg::externs::FreeExecutorState(es)) }
}
pub(super) fn check_qual(
    oid: u32,
    value: i64,
    att: i32,
    input: *mut SiftAggInput,
    expr: *mut SiftAggVexpr,
) -> TestResult<bool> {
    let mut ok = false;
    call_host(|err| unsafe {
        sift_check_qual(u64::from(oid), value, att, input, expr, &mut ok, err)
    })?;
    Ok(ok)
}
pub(super) fn check_bind(input: *mut SiftAggInput, es: *mut PgExecutorState) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_bind(input, es, err) })
}
pub(super) fn check_connect() -> TestResult<()> {
    call_host(|err| unsafe { sift_check_connect(err) })
}
pub(super) fn check_disconnect() -> TestResult<()> {
    call_host(|err| unsafe { sift_check_disconnect(err) })
}
pub(super) fn check_hooks(remove: bool) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_hooks(remove, err) })
}
pub(super) fn check_restore() -> TestResult<()> {
    call_host(|err| unsafe { sift_check_restore(err) })
}
pub(super) fn check_execute(sql: *mut c_char) -> TestResult<(u64, i32)> {
    let (mut rows, mut cols) = (0u64, 0i32);
    call_host(|err| unsafe { sift_check_execute(sql, &mut rows, &mut cols, err) })?;
    Ok((rows, cols))
}
pub(super) fn check_value(row: u64, col: i32) -> TestResult<*mut c_char> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_value(row, col, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_rls(sql: *mut c_char) -> TestResult<bool> {
    let mut out = false;
    call_host(|err| unsafe { sift_check_rls(sql, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_rows(
    oid: u32,
    ctx: *mut HostMemCtx,
    es: *mut PgExecutorState,
    atts: *mut i16,
) -> TestResult<(*mut PgTupleDesc, *mut HeapTupleData, u64)> {
    let (mut desc, mut count, mut rows, mut len) = (ptr::null_mut(), 0i32, ptr::null_mut(), 0u64);
    call_host(|err| unsafe {
        sift_check_rows(
            u64::from(oid),
            ctx,
            es,
            atts,
            &mut desc,
            &mut count,
            &mut rows,
            &mut len,
            err,
        )
    })?;
    Ok((desc, rows, len))
}
pub(super) fn check_attribute(
    tuple: *mut HeapTupleData,
    att: i32,
    desc: *mut PgTupleDesc,
) -> TestResult<Option<u64>> {
    let (mut isnull, mut val) = (false, 0u64);
    call_host(|err| unsafe { sift_check_attribute(tuple, att, desc, &mut isnull, &mut val, err) })?;
    Ok((!isnull).then_some(val))
}
pub(super) fn check_filter(
    oid: u32,
    sql: *mut c_char,
    value: u64,
    isnull: bool,
    input: *mut SiftAggInput,
    expr: *mut SiftAggVexpr,
) -> TestResult<(i32, bool)> {
    let (mut att, mut ok) = (0i32, false);
    call_host(|err| unsafe {
        sift_check_filter(
            u64::from(oid),
            sql,
            value,
            isnull,
            input,
            expr,
            &mut att,
            &mut ok,
            err,
        )
    })?;
    Ok((att, ok))
}
pub(super) fn check_upper(
    mask: i32,
    root: *mut HostPlannerInfo,
    stage: i64,
    input: *mut HostRelOptInfo,
    output: *mut HostRelOptInfo,
    extra: *mut c_void,
) {
    let _ =
        call_host(|err| unsafe { sift_check_upper(mask, root, stage, input, output, extra, err) });
}
pub(super) fn check_rel(
    mask: i32,
    root: *mut HostPlannerInfo,
    rel: *mut HostRelOptInfo,
    rte: *mut RangeTblEntry,
    id: u64,
) -> TestResult<(i64, i64, f64, f64, bool, bool)> {
    let (mut preds, mut rest, mut before, mut after, mut ok, mut found) =
        (0, 0, 0.0, 0.0, false, false);
    call_host(|err| unsafe {
        sift_check_rel(
            mask,
            root,
            rel,
            rte,
            id,
            &mut preds,
            &mut rest,
            &mut before,
            &mut after,
            &mut ok,
            &mut found,
            err,
        )
    })?;
    Ok((preds, rest, before, after, ok, found))
}
pub(super) fn check_guards() -> TestResult<i32> {
    let mut out = 0i32;
    call_host(|err| unsafe { sift_check_guards(&mut out, err) })?;
    Ok(out)
}
