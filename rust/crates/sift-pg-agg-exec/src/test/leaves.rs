use crate::abi::par::{CSiftParCoord, SIFT_PAR_SHM_ALIGN};
use crate::abi::spec::CSiftAggSpec;
use crate::guard::call_host;
use crate::par::radix::{sift_par_coord_init, sift_par_leader_queues, sift_par_worker_attach};
use crate::test::pg::TestResult;
use crate::vexpr::dkey::{sift_vexpr_ctx_free, sift_vexpr_ctx_new, sift_vexpr_eval};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::handles::{
    SiftAggExplainStats, SiftAggGroup, SiftAggInput, SiftAggSpec, SiftAggVexpr, SiftCostInputs, SiftParCoord,
    SiftStoreOps, SiftVexprCtx, SiftVexprIn, SiftVexprOut, SiftVexprProg, ZoneOff,
};
use sift_abi::{
    HostCallInfo, HostMemCtx, HostPlannerInfo, HostRelOptInfo, PgExecutorState, PgTupleDesc, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::sys::pg::{self as pg_sys, HeapTupleData, ParallelContext, RangeTblEntry, ReturnSetInfo};

sift_pg_base::pg_status! {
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
    pub(super) fn sift_check_upper(mask: i32, root: *mut HostPlannerInfo, stage: i64, input: *mut HostRelOptInfo, output: *mut HostRelOptInfo, extra: *mut c_void);
    fn sift_check_rel(mask: i32, root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, rte: *mut RangeTblEntry, id: u64, preds: *mut i64, rest: *mut i64, before: *mut f64, after: *mut f64, ok: *mut bool, found: *mut bool);
    fn sift_check_guards(result: *mut i32);
}
#[inline]
pub(super) unsafe fn sift_check_interrupt(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::pg::externs::check_interrupts_eb(err) }
}

const PAR_KEY_COORD: u64 = 0x5200_0000_0000_0001;
const PAR_KEY_DATA: u64 = 0x5200_0000_0000_0002;

#[inline]
const fn buffer_align(sz: usize) -> usize {
    (sz + 31) & !31
}

pub(super) fn check_arg(fcinfo: &HostCallInfo, idx: i32) -> (u64, bool, i32) {
    // SAFETY: `fcinfo` is the active PostgreSQL `FunctionCallInfoBaseData`.
    unsafe {
        let fc = &*fcinfo.as_ptr().cast::<pg_sys::FunctionCallInfoBaseData>();
        let count = i32::from(fc.nargs);
        if idx < 0 || idx >= count {
            return (0, true, count);
        }
        let arg = &*(&raw const fc.args).cast::<pg_sys::NullableDatum>().add(idx as usize);
        if arg.isnull { (0, true, count) } else { (arg.value as u64, false, count) }
    }
}
pub(super) fn check_cstring(datum: u64) -> TestResult<String> {
    // SAFETY: `datum` is a PostgreSQL `text` datum.
    unsafe {
        pg_try_call(|| {
            let t = pg_sys::pg_detoast_datum_packed(datum as usize as *mut pg_sys::varlena).cast();
            let p = pg_sys::text_to_cstring(t);
            sift_pg_base::cstr::cstr_lossy(p).into_owned()
        })
    }
}
pub(super) fn check_unpack(arr_datum: u64, oid: u32) -> TestResult<(Vec<u64>, Vec<bool>)> {
    // SAFETY: `arr_datum` is a PostgreSQL array of element type `oid`.
    unsafe {
        pg_try_call(|| {
            let len: i16 = if oid == pg_sys::INT4OID || oid == pg_sys::DATEOID {
                4
            } else if oid == pg_sys::BOOLOID {
                1
            } else if oid == pg_sys::TEXTOID || oid == pg_sys::JSONBOID || oid == pg_sys::NUMERICOID {
                -1
            } else {
                8
            };
            let align: c_char = (if len == 8 {
                b'd'
            } else if len == 1 {
                b'c'
            } else {
                b'i'
            }) as c_char;
            let arr = pg_sys::pg_detoast_datum(arr_datum as usize as *mut pg_sys::varlena).cast::<pg_sys::ArrayType>();
            let (mut vals, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            pg_sys::deconstruct_array(arr, oid, c_int::from(len), len > 0, align, &mut vals, &mut nulls, &mut count);
            let n = count.max(0) as usize;
            (
                sift_pg_base::guard::opt_slice(vals.cast::<u64>().cast_const(), n).to_vec(),
                sift_pg_base::guard::opt_slice(nulls.cast_const(), n).to_vec(),
            )
        })
    }
}
pub(super) fn check_srf(fcinfo: &HostCallInfo) -> TestResult<Option<core::ptr::NonNull<ReturnSetInfo>>> {
    // SAFETY: `fcinfo` is a live SRF call.
    unsafe {
        pg_try_call(|| {
            let fc = fcinfo.as_ptr().cast::<pg_sys::FunctionCallInfoBaseData>();
            sift_pg_base::pg::server::InitMaterializedSRF(fc.cast(), 0);
            core::ptr::NonNull::new((*fc).resultinfo.cast::<ReturnSetInfo>())
        })
    }
}
pub(super) fn check_put(set: &mut ReturnSetInfo, vals: &[u64], nulls: &[bool]) -> TestResult<()> {
    // SAFETY: `set` was initialized by `InitMaterializedSRF` and `vals`/`nulls` match its `setDesc`.
    unsafe {
        pg_try_call(|| {
            pg_sys::tuplestore_putvalues(set.setResult, set.setDesc, vals.as_ptr().cast::<usize>(), nulls.as_ptr());
        })
    }
}
pub(super) fn check_record(fcinfo: &HostCallInfo, vals: &[u64], nulls: &[bool]) -> TestResult<u64> {
    // SAFETY: `fcinfo` is declared to return a composite row matching `vals`/`nulls`.
    unsafe {
        pg_try_call(|| {
            sift_pg_base::pg::server::sift_result_row(
                fcinfo.as_ptr(),
                vals.as_ptr().cast_mut(),
                nulls.as_ptr().cast_mut(),
            )
        })
    }
}
pub(super) fn check_array(vals: &[u64], nulls: Option<&[bool]>, oid: u32) -> TestResult<u64> {
    // SAFETY: `vals` (and optional `nulls`) have `vals.len()` entries of type `oid`.
    unsafe {
        pg_try_call(|| {
            let count = vals.len() as c_int;
            let ptr = if oid == pg_sys::INT8OID {
                sift_pg_base::pg::externs::construct_array_builtin(
                    vals.as_ptr().cast::<usize>().cast_mut(),
                    count,
                    pg_sys::INT8OID,
                )
                .cast::<c_void>()
            } else {
                let mut dims = [count];
                let mut lbs = [1i32];
                pg_sys::construct_md_array(
                    vals.as_ptr().cast::<usize>().cast_mut(),
                    nulls.map_or(ptr::null_mut(), |n| n.as_ptr().cast_mut()),
                    1,
                    dims.as_mut_ptr(),
                    lbs.as_mut_ptr(),
                    pg_sys::TEXTOID,
                    -1,
                    false,
                    b'i' as c_char,
                )
                .cast::<c_void>()
            };
            crate::abi::pg_leaves::p_u64(ptr)
        })
    }
}
pub(super) fn check_datum_fmt(sub: i32, datum: u64, f0: f64, n1: i32) -> TestResult<String> {
    // SAFETY: calls PostgreSQL output functions on valid datums inside `pg_try_call`.
    unsafe {
        pg_try_call(|| {
            let p = match sub {
                0 => pg_sys::DirectFunctionCall1Coll(Some(pg_sys::numeric_out), 0, datum as usize) as *mut c_char,
                1 => pg_sys::OidOutputFunctionCall(pg_sys::TIMESTAMPOID, datum as usize),
                2 => pg_sys::OidOutputFunctionCall(pg_sys::TIMESTAMPTZOID, datum as usize),
                3 => pg_sys::float8out_internal(f0),
                _ => pg_sys::OidOutputFunctionCall(n1 as u32, datum as usize),
            };
            sift_pg_base::cstr::cstr_lossy(p).into_owned()
        })
    }
}
pub(super) fn check_exists(datum: u64, key: &CStr) -> TestResult<bool> {
    // SAFETY: `datum` is a `jsonb` datum and `key` is NUL-terminated.
    unsafe {
        pg_try_call(|| {
            let txt = sift_pg_base::pg::server::cstring_to_text_with_len(key.as_ptr(), key.to_bytes().len() as c_int);
            pg_sys::DirectFunctionCall2Coll(Some(pg_sys::jsonb_exists), 0, datum as usize, txt as usize) != 0
        })
    }
}
pub(super) fn check_divide(value: i64, scale: i32) -> TestResult<u64> {
    // SAFETY: `int64_div_fast_to_numeric` returns a palloc'd `Numeric` in the current context.
    unsafe {
        pg_try_call(|| crate::abi::pg_leaves::p_u64(pg_sys::int64_div_fast_to_numeric(value, scale).cast::<c_void>()))
    }
}
pub(super) fn check_output_info(oid: i32) -> TestResult<u32> {
    // SAFETY: looks up the PG output function OID for type `oid`.
    unsafe {
        pg_try_call(|| {
            let mut output = 0u32;
            let mut varlena = false;
            pg_sys::getTypeOutputInfo(oid as u32, &mut output, &mut varlena);
            output
        })
    }
}
pub(super) fn check_error(code: i32, msg: &str) -> sift_host::SiftError {
    let cs = std::ffi::CString::new(msg).unwrap_or_else(|_| std::ffi::CString::new("error").unwrap_or_default());
    // SAFETY: raises a PostgreSQL ERROR inside `pg_try_call` and converts it to `SiftError`.
    let res = unsafe {
        pg_try_call(|| {
            if pg_sys::errstart(pg_sys::ERROR as c_int, ptr::null()) {
                pg_sys::errcode(if code != 0 { code } else { pg_sys::ERRCODE_INTERNAL_ERROR as c_int });
                pg_sys::errmsg_internal(c"%s".as_ptr(), cs.as_ptr());
                pg_sys::errfinish(c"leaves.rs".as_ptr(), line!() as c_int, c"check_error".as_ptr());
            }
        })
    };
    match res {
        Err(e) => e,
        Ok(()) => SiftError::invariant(msg.to_owned()),
    }
}
pub(super) fn check_mcxt_create() -> TestResult<*mut HostMemCtx> {
    sift_pg_base::pg::mcxt::mcxt_create_small_here(c"sift test ctx")
}
pub(super) fn check_mcxt_delete(ctx: McxtRef<'_>) -> TestResult<()> {
    // SAFETY: caller owns `ctx` and drops no references after deletion.
    unsafe { host_mcxt_delete(ctx.as_ptr()) }
}
pub(super) fn check_zone() -> TestResult<*mut ZoneOff> {
    // SAFETY: allocates a `ZoneOff` in `CurrentMemoryContext` for `session_timezone`.
    unsafe { pg_try_call(|| crate::host::zone_open_session().map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr)) }
}
pub(super) fn check_explain(
    verbose: bool,
    json: bool,
    stats: &mut SiftAggExplainStats,
    workers: i32,
) -> TestResult<String> {
    // SAFETY: `NewExplainState` returns a palloc'd `ExplainState`; `sift_agg_explain` writes into `es.str_`.
    unsafe {
        pg_try_call(|| {
            let es = pg_sys::NewExplainState();
            (*es).analyze = true;
            (*es).verbose = verbose;
            (*es).format = if json { pg_sys::ExplainFormat(2) } else { pg_sys::ExplainFormat::EXPLAIN_FORMAT_TEXT };
            (*es).indent = 1;
            pg_sys::ExplainBeginOutput(es);
            crate::host::sift_agg_explain(es.cast(), stats.as_ptr().cast(), c"avx512".as_ptr(), workers, workers);
            pg_sys::ExplainEndOutput(es);
            sift_pg_base::cstr::cstr_lossy((*(*es).str_).data).into_owned()
        })
    }
}
pub(super) fn check_workers(
    input: &mut SiftCostInputs,
    rows: f64,
    parallel: bool,
    force: bool,
    max_workers: i32,
) -> TestResult<(i32, f64, f64)> {
    let (mut startup, mut total) = (0.0f64, 0.0f64);
    let workers = crate::host::sift_agg_choose_workers_test(
        input,
        rows,
        parallel,
        force,
        0.0,
        max_workers,
        &mut startup,
        &mut total,
    );
    Ok((workers, startup, total))
}
pub(super) fn check_group(spec: &mut SiftAggSpec) -> TestResult<*mut SiftAggGroup> {
    // SAFETY: `spec` is a valid `CSiftAggSpec`; descriptor and group live in `CurrentMemoryContext`.
    unsafe {
        pg_try_call(|| {
            let cs = &*spec.as_ptr().cast::<CSiftAggSpec>();
            let (nkeys, naggs) = (cs.keys.count(), cs.calls.count());
            let td = pg_sys::tuple_desc(nkeys + naggs, |td| {
                if nkeys > 0 {
                    pg_sys::TupleDescInitEntry(td, 1, c"k".as_ptr(), pg_sys::INT4OID, -1, 0);
                }
                for j in 0..naggs {
                    pg_sys::TupleDescInitEntry(td, (nkeys + 1 + j) as i16, c"n".as_ptr(), pg_sys::INT8OID, -1, 0);
                }
            });
            crate::host::sift_agg_group_new(
                spec.as_ptr().cast(),
                sift_pg_base::pg::externs::CurrentMemoryContext,
                pg_sys::BlessTupleDesc(td).cast(),
            )
            .cast()
        })
    }
}
pub(super) fn check_eval(
    prog: &mut SiftVexprProg,
    input: &SiftVexprIn,
    mask: &mut [u64],
    count: i32,
    out: &mut SiftVexprOut,
) -> TestResult<*mut SiftVexprCtx> {
    if count < 0 || (count as usize).div_ceil(64) > mask.len() {
        return Err(SiftError::invariant("eval mask shorter than row count").into());
    }
    // SAFETY: `prog`, `input`, `mask`, and `out` are valid for `count` rows.
    unsafe {
        pg_try_call(|| {
            let ctx = sift_vexpr_ctx_new(sift_pg_base::pg::externs::CurrentMemoryContext);
            sift_vexpr_eval(
                ctx.as_mut(),
                prog.as_ptr().cast::<sift_pg_base::abi::agg_types::CSiftVexprProg>().as_ref(),
                input.as_ptr().cast(),
                mask.as_ptr(),
                count as u16,
                out.as_ptr().cast::<crate::vexpr_eval::CSiftVexprOut>().as_mut(),
            );
            ctx.cast()
        })
    }
}
pub(super) fn check_free(ctx: &mut SiftVexprCtx) -> TestResult<()> {
    // SAFETY: `ctx` was allocated by `check_eval`.
    unsafe { pg_try_call(|| sift_vexpr_ctx_free(ctx.as_ptr().cast())) }
}
pub(super) fn check_launch(
    workers: i32,
    coord_size: u64,
    chunks: u64,
    parts: i64,
    batch: i64,
    data: &[u8],
) -> TestResult<(*mut ParallelContext, *mut SiftParCoord, *mut c_void, i32)> {
    // SAFETY: launches a PostgreSQL parallel context with `sift_radix_test_worker` and two DSM chunks.
    unsafe {
        pg_try_call(|| {
            pg_sys::EnterParallelMode();
            let pcxt = pg_sys::CreateParallelContext(c"pg_sift".as_ptr(), c"sift_radix_test_worker".as_ptr(), workers);
            let bytes = data.len();
            (*pcxt).estimator.space_for_chunks += buffer_align(coord_size as usize);
            (*pcxt).estimator.space_for_chunks += buffer_align(bytes + SIFT_PAR_SHM_ALIGN);
            (*pcxt).estimator.number_of_keys += 2;
            pg_sys::InitializeParallelDSM(pcxt);
            if (*pcxt).seg.is_null() {
                return Err(SiftError::oom("no shared memory for the parallel test", ""));
            }
            let raw_sh = pg_sys::shm_toc_allocate((*pcxt).toc, bytes + SIFT_PAR_SHM_ALIGN);
            let sh_p = raw_sh.map_addr(|a| (a + (SIFT_PAR_SHM_ALIGN - 1)) & !(SIFT_PAR_SHM_ALIGN - 1));
            if bytes > 0 {
                sift_pg_base::guard::copy_opt(data.as_ptr(), sh_p.cast::<u8>(), bytes);
            }
            let coord_raw = pg_sys::shm_toc_allocate((*pcxt).toc, coord_size as usize);
            let coord =
                sift_par_coord_init(coord_raw, (*pcxt).seg.cast(), chunks as u32, workers, parts as u32, batch as u32);
            pg_sys::shm_toc_insert((*pcxt).toc, PAR_KEY_COORD, coord.cast());
            pg_sys::shm_toc_insert((*pcxt).toc, PAR_KEY_DATA, sh_p);
            pg_sys::LaunchParallelWorkers(pcxt);
            let queues = sift_par_leader_queues(coord, (*pcxt).seg.cast(), pcxt.cast()).cast::<c_void>();
            Ok((pcxt, coord.cast::<SiftParCoord>(), queues, (*pcxt).nworkers_launched))
        })?
    }
}
pub(super) fn check_finish(
    ctx: &mut ParallelContext,
    coord: &mut SiftParCoord,
) -> TestResult<(u64, u64, u64, i64, i64)> {
    // SAFETY: `ctx` and `coord` were created by `check_launch`.
    unsafe {
        pg_try_call(|| {
            pg_sys::WaitForParallelWorkersToFinish(ctx);
            let c = &*coord.as_ptr().cast::<CSiftParCoord>();
            let mut spilled = 0i64;
            for i in 0..(c.n_parts as usize) {
                spilled += i64::from(c.parts[i].spilled.load(Ordering::Relaxed));
            }
            let rows = c.total_rows_scanned.load(Ordering::Relaxed);
            let groups = c.total_groups_out.load(Ordering::Relaxed);
            let chunks = u64::from(c.next_free_chunk.load(Ordering::Relaxed).min(c.max_chunks));
            let parts = i64::from(c.n_parts);
            pg_sys::DestroyParallelContext(ctx);
            pg_sys::ExitParallelMode();
            (rows, groups, chunks, parts, spilled)
        })
    }
}
pub(super) fn check_attach(
    seg: &c_void,
    toc: &c_void,
) -> TestResult<(*mut SiftParCoord, *mut c_void, *mut sift_abi::handles::ShmMqHandle)> {
    // SAFETY: `seg` and `toc` are the parallel worker's DSM segment and TOC.
    unsafe {
        pg_try_call(|| {
            let coord = pg_sys::shm_toc_lookup(ptr::from_ref(toc).cast_mut().cast(), PAR_KEY_COORD, false);
            let data = pg_sys::shm_toc_lookup(ptr::from_ref(toc).cast_mut().cast(), PAR_KEY_DATA, false);
            let queue = sift_par_worker_attach(coord.cast(), ptr::from_ref(seg).cast_mut());
            (coord.cast::<SiftParCoord>(), data, queue.cast())
        })
    }
}
pub(super) fn check_detach(queue: &mut sift_abi::handles::ShmMqHandle) -> TestResult<()> {
    // SAFETY: `queue` was attached by `check_attach`.
    unsafe { pg_try_call(|| pg_sys::shm_mq_detach(ptr::from_mut(queue).cast())) }
}
pub(super) fn check_rows_scanned(coord: &SiftParCoord, count: u64) {
    // SAFETY: `coord` is a live shared `CSiftParCoord`.
    unsafe {
        (*coord.as_ptr().cast::<CSiftParCoord>()).total_rows_scanned.fetch_add(count, Ordering::Relaxed);
    }
}
pub(super) fn check_groups_out(coord: &SiftParCoord, count: u64) {
    // SAFETY: `coord` is a live shared `CSiftParCoord`.
    unsafe {
        (*coord.as_ptr().cast::<CSiftParCoord>()).total_groups_out.fetch_add(count, Ordering::Relaxed);
    }
}
pub(super) fn check_store(oid: u32, table: bool) -> TestResult<*mut SiftStoreOps> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_store(u64::from(oid), table, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_input(oid: u32, table: bool, input: &mut SiftAggInput) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_input(u64::from(oid), table, input.as_ptr(), err) })
}
pub(super) fn check_estate() -> TestResult<(*mut PgExecutorState, *mut HostMemCtx)> {
    let (mut es, mut old) = (ptr::null_mut(), ptr::null_mut());
    call_host(|err| unsafe { sift_check_estate(&mut es, &mut old, err) })?;
    Ok((es, old))
}
pub(super) fn check_free_estate(es: &PgExecutorState) -> TestResult<()> {
    unsafe { pg_try_call(|| sift_pg_base::pg::externs::FreeExecutorState(es.as_ptr())) }
}
pub(super) fn check_qual(
    oid: u32,
    value: i64,
    att: i32,
    input: &mut SiftAggInput,
    expr: &mut SiftAggVexpr,
) -> TestResult<bool> {
    let mut ok = false;
    call_host(|err| unsafe {
        sift_check_qual(u64::from(oid), value, att, input.as_ptr(), expr.as_ptr(), &mut ok, err)
    })?;
    Ok(ok)
}
pub(super) fn check_bind(input: &mut SiftAggInput, es: &PgExecutorState) -> TestResult<()> {
    call_host(|err| unsafe { sift_check_bind(input.as_ptr(), es.as_ptr(), err) })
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
pub(super) fn check_execute(sql: &CStr) -> TestResult<(u64, i32)> {
    let (mut rows, mut cols) = (0u64, 0i32);
    call_host(|err| unsafe { sift_check_execute(sql.as_ptr().cast_mut(), &mut rows, &mut cols, err) })?;
    Ok((rows, cols))
}
pub(super) fn check_value(row: u64, col: i32) -> TestResult<*mut c_char> {
    let mut out = ptr::null_mut();
    call_host(|err| unsafe { sift_check_value(row, col, &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_rls(sql: &CStr) -> TestResult<bool> {
    let mut out = false;
    call_host(|err| unsafe { sift_check_rls(sql.as_ptr().cast_mut(), &mut out, err) })?;
    Ok(out)
}
pub(super) fn check_rows(
    oid: u32,
    ctx: McxtRef<'_>,
    es: &PgExecutorState,
    atts: &mut [i16; 32],
) -> TestResult<(*mut PgTupleDesc, *mut HeapTupleData, u64)> {
    let (mut desc, mut count, mut rows, mut len) = (ptr::null_mut(), 0i32, ptr::null_mut(), 0u64);
    call_host(|err| unsafe {
        sift_check_rows(
            u64::from(oid),
            ctx.as_ptr(),
            es.as_ptr(),
            atts.as_mut_ptr(),
            &mut desc,
            &mut count,
            &mut rows,
            &mut len,
            err,
        )
    })?;
    Ok((desc, rows, len))
}
pub(super) fn check_attribute(tuple: &HeapTupleData, att: i32, desc: &PgTupleDesc) -> TestResult<Option<u64>> {
    let (mut isnull, mut val) = (false, 0u64);
    call_host(|err| unsafe {
        sift_check_attribute((tuple as *const HeapTupleData).cast_mut(), att, desc.as_ptr(), &mut isnull, &mut val, err)
    })?;
    Ok((!isnull).then_some(val))
}
pub(super) fn check_filter(
    oid: u32,
    sql: &CStr,
    value: u64,
    isnull: bool,
    input: &mut SiftAggInput,
    expr: &mut SiftAggVexpr,
) -> TestResult<(i32, bool)> {
    let (mut att, mut ok) = (0i32, false);
    call_host(|err| unsafe {
        sift_check_filter(
            u64::from(oid),
            sql.as_ptr().cast_mut(),
            value,
            isnull,
            input.as_ptr(),
            expr.as_ptr(),
            &mut att,
            &mut ok,
            err,
        )
    })?;
    Ok((att, ok))
}
pub(super) fn check_rel(
    mask: i32,
    root: &HostPlannerInfo,
    rel: &HostRelOptInfo,
    rte: &RangeTblEntry,
    id: u64,
) -> TestResult<(i64, i64, f64, f64, bool, bool)> {
    let (mut preds, mut rest, mut before, mut after, mut ok, mut found) = (0, 0, 0.0, 0.0, false, false);
    call_host(|err| unsafe {
        sift_check_rel(
            mask,
            root.as_ptr(),
            rel.as_ptr(),
            (rte as *const RangeTblEntry).cast_mut(),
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
