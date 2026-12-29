use crate::test::pg::{SiftTestPgArgs, TestResult};
use core::ffi::{CStr, c_int, c_void};
use sift_abi::handles::{
    HeapTupleData, ParallelContext, RangeTblEntry, ReturnSetInfo, SiftAggExplainStats,
    SiftAggGroup, SiftAggInput, SiftAggSpec, SiftAggVexpr, SiftCostInputs, SiftParCoord,
    SiftStoreOps, SiftVexprCtx, SiftVexprIn, SiftVexprOut, SiftVexprProg, ZoneOff,
};
use sift_abi::{SiftErrBuf, SiftStatus};
#[inline]
unsafe fn try_test<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    struct TestTryState<F>(Option<F>);
    unsafe extern "C" fn tramp<F: FnOnce()>(arg: *mut c_void) {
        let st = unsafe { &mut *arg.cast::<TestTryState<F>>() };
        if let Some(func) = st.0.take() {
            func();
        }
    }
    let mut st = TestTryState(Some(f));
    unsafe { sift_pg_base::pg::externs::sift_host_try_thunk(tramp::<F>, (&raw mut st).cast(), err) }
}
sift_pg_base::pg_extern! {
    fn sift_check_arg(fc: *mut sift_abi::HostCallInfo, index: i32, count: *mut i32, isnull: *mut bool, value: *mut u64) -> SiftStatus;
    fn sift_check_rows_scanned(coord: *mut SiftParCoord, count: u64) -> SiftStatus;
    fn sift_check_groups_out(coord: *mut SiftParCoord, count: u64) -> SiftStatus;
    fn sift_check_metadata(desc: *mut sift_abi::PgTupleDesc, att: i32, oid: *mut u64, typmod: *mut i64, length: *mut i64, byval: *mut bool) -> SiftStatus;
}
sift_pg_base::pg_status! {
    fn sift_check_cstring(value: u64, result: *mut *mut core::ffi::c_char);
    fn sift_check_unpack(value: u64, element: i32, values: *mut *mut u64, nulls: *mut *mut bool, count: *mut i32);
    fn sift_check_srf(fc: *mut sift_abi::HostCallInfo, result: *mut *mut ReturnSetInfo);
    fn sift_check_put(set: *mut ReturnSetInfo, values: *mut u64, nulls: *mut bool);
    fn sift_check_record(fc: *mut sift_abi::HostCallInfo, values: *mut u64, nulls: *mut bool, result: *mut u64);
    fn sift_check_array(values: *mut u64, nulls: *mut bool, count: i32, oid: i32, result: *mut u64);
    fn sift_check_numeric(value: u64, result: *mut *mut core::ffi::c_char);
    fn sift_check_timestamp(value: u64, result: *mut *mut core::ffi::c_char);
    fn sift_check_timestamptz(value: u64, result: *mut *mut core::ffi::c_char);
    fn sift_check_float(value: f64, result: *mut *mut core::ffi::c_char);
    fn sift_check_output(oid: i32, value: u64, result: *mut *mut core::ffi::c_char);
    fn sift_check_exists(value: u64, str: *mut core::ffi::c_char, result: *mut bool);
    fn sift_check_divide(value: i64, scale: i32, result: *mut u64);
    fn sift_check_scale(value: u64, scale: i32, result: *mut i64);
    fn sift_check_output_info(oid: i32, result: *mut u64);
    #[link_name = "sift_pg_check_interrupts"]
    fn sift_check_interrupt();
    pub(super) fn sift_check_error(code: i32, message: *mut core::ffi::c_char);
    fn sift_check_zone(result: *mut *mut ZoneOff);
    fn sift_check_explain(verbose: bool, json: bool, stats: *mut SiftAggExplainStats, count: i32, result: *mut *mut core::ffi::c_char);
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
    fn sift_check_estate(result: *mut *mut sift_abi::PgExecutorState, old: *mut *mut sift_abi::HostMemCtx);
    fn sift_check_qual(oid: u64, value: i64, att: i32, input: *mut SiftAggInput, expr: *mut SiftAggVexpr, result: *mut bool);
    fn sift_check_bind(input: *mut SiftAggInput, es: *mut sift_abi::PgExecutorState);
    fn sift_check_connect();
    fn sift_check_disconnect();
    fn sift_check_hooks(remove: bool);
    fn sift_check_restore();
    fn sift_check_execute(sql: *mut core::ffi::c_char, rows: *mut u64, cols: *mut i32);
    fn sift_check_value(row: u64, col: i32, result: *mut *mut core::ffi::c_char);
    fn sift_check_rls(sql: *mut core::ffi::c_char, result: *mut bool);
    fn sift_check_rows(oid: u64, ctx: *mut sift_abi::HostMemCtx, es: *mut sift_abi::PgExecutorState, atts: *mut i16, desc: *mut *mut sift_abi::PgTupleDesc, count: *mut i32, result: *mut *mut sift_abi::handles::HeapTupleData, length: *mut u64);
    fn sift_check_attribute(tuple: *mut HeapTupleData, att: i32, desc: *mut sift_abi::PgTupleDesc, isnull: *mut bool, value: *mut u64);
    fn sift_check_filter(oid: u64, sql: *mut core::ffi::c_char, value: u64, isnull: bool, input: *mut SiftAggInput, expr: *mut SiftAggVexpr, att: *mut i32, ok: *mut bool);
    fn sift_check_upper(mask: i32, root: *mut sift_abi::HostPlannerInfo, stage: i64, input: *mut sift_abi::HostRelOptInfo, output: *mut sift_abi::HostRelOptInfo, extra: *mut c_void);
    fn sift_check_rel(mask: i32, root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, rte: *mut RangeTblEntry, id: u64, preds: *mut i64, rest: *mut i64, before: *mut f64, after: *mut f64, ok: *mut bool, found: *mut bool);
    fn sift_check_guards(result: *mut i32);
}
pub fn pg_op(op: u32, a: &mut SiftTestPgArgs, err: *mut SiftErrBuf) -> TestResult<()> {
    let st = unsafe {
        match (op, a.n0) {
            (1, _) => sift_check_arg(a.p0.cast(), a.n0, &mut a.n1, &mut a.b0, &mut a.u0),
            (2, 0) => sift_check_cstring(a.u0, (&raw mut a.p0).cast(), err),
            (2, _) => try_test(err, || {
                let s = CStr::from_ptr(a.p0.cast());
                a.u0 = crate::abi::pg_leaves::p_u64(
                    sift_pg_base::pg::server::cstring_to_text_with_len(
                        s.as_ptr(),
                        s.to_bytes().len() as c_int,
                    ),
                );
            }),
            (3, _) => sift_check_unpack(
                a.u0,
                a.n0,
                (&raw mut a.p0).cast(),
                (&raw mut a.p1).cast(),
                &mut a.n1,
                err,
            ),
            (4, _) => sift_check_srf(a.p0.cast(), (&raw mut a.p1).cast(), err),
            (5, _) => sift_check_put(a.p0.cast(), a.p1.cast(), a.p2.cast(), err),
            (6, _) => sift_check_record(a.p0.cast(), a.p1.cast(), a.p2.cast(), &mut a.u0, err),
            (7, _) => sift_check_array(a.p0.cast(), a.p1.cast(), a.n0, a.n1, &mut a.u0, err),
            (8, 0) => sift_check_numeric(a.u0, (&raw mut a.p0).cast(), err),
            (8, 1) => sift_check_timestamp(a.u0, (&raw mut a.p0).cast(), err),
            (8, 2) => sift_check_timestamptz(a.u0, (&raw mut a.p0).cast(), err),
            (8, 3) => sift_check_float(a.f0, (&raw mut a.p0).cast(), err),
            (8, 4) => sift_check_output(a.n1, a.u0, (&raw mut a.p0).cast(), err),
            (8, 5) => sift_check_exists(a.u0, a.p1.cast(), &mut a.b0, err),
            (8, 6) => try_test(err, || {
                a.b0 = crate::abi::pg_sys::numeric_is_nan(a.u0 as usize as *mut c_void);
            }),
            (8, 7) => sift_check_divide(a.i0, a.n1, &mut a.u0, err),
            (8, 8) => sift_check_scale(a.u0, a.n1, &mut a.i0, err),
            (8, 10) => sift_check_output_info(a.n1, &mut a.u0, err),
            (8, _) => {
                a.u0 = u64::from((a.f0 as f32).to_bits());
                SiftStatus::Ok
            }
            (9, 0) => sift_check_interrupt(err),
            (9, 1) => sift_check_error(a.n1, a.p0.cast(), err),
            (9, 2) => try_test(err, || {
                a.p0 = sift_pg_base::pg::server::MemoryContextAllocAligned(
                    sift_pg_base::pg::mcxt_current(),
                    a.u0 as usize,
                    if a.u1 != 0 { a.u1 as usize } else { 8 },
                    if a.b0 { 4 } else { 0 },
                )
                .cast();
            }),
            (9, 3) => sift_pg_base::pg::externs::sift_host_pg_mcxt_create_small(
                sift_pg_base::pg::mcxt_current(),
                c"sift test ctx".as_ptr(),
                (&raw mut a.p0).cast(),
                err,
            ),
            (9, 4) => sift_pg_base::pg::externs::sift_host_pg_mcxt_delete(a.p0.cast(), err),
            (9, 5) => {
                a.p1 = sift_pg_base::pg::mcxt_switch(a.p0.cast()).cast();
                SiftStatus::Ok
            }
            (9, 6) => {
                a.i0 = i64::from(sift_pg_base::pg::externs::work_mem);
                SiftStatus::Ok
            }
            (9, 7) => sift_check_zone((&raw mut a.p0).cast(), err),
            (9, _) => {
                a.p0 = sift_pg_base::pg::mcxt_current().cast();
                SiftStatus::Ok
            }
            (10, _) => {
                sift_check_explain(a.b1, a.b0, a.p0.cast(), a.n0, (&raw mut a.p1).cast(), err)
            }
            (11, 0) => sift_check_workers(
                a.p0.cast(),
                a.f0,
                a.b0,
                a.b1,
                a.n1,
                &mut a.n1,
                &mut a.f0,
                &mut a.f1,
                err,
            ),
            (11, 1) => sift_check_group(a.p0.cast(), (&raw mut a.p1).cast(), err),
            (11, 2) => sift_check_eval(
                a.p0.cast(),
                a.p1.cast(),
                a.p2.cast(),
                a.n1,
                a.p3.cast(),
                (&raw mut a.p0).cast(),
                err,
            ),
            (11, 3) => sift_check_free(a.p0.cast(), err),
            (12, 0) => sift_check_launch(
                a.n1,
                a.u0,
                a.u1,
                a.u2,
                a.i0,
                a.i1,
                a.p0.cast(),
                (&raw mut a.p1).cast(),
                &mut a.p2,
                &mut a.p3,
                &mut a.n1,
                err,
            ),
            (12, 1) => sift_check_finish(
                a.p1.cast(),
                a.p2.cast(),
                &mut a.u0,
                &mut a.u1,
                &mut a.u2,
                &mut a.i0,
                &mut a.i1,
                err,
            ),
            (12, 2) => sift_check_attach(
                a.p0,
                a.p1,
                (&raw mut a.p2).cast(),
                &mut a.p3,
                &mut a.u0,
                err,
            ),
            (12, 3) => sift_check_detach(a.u0, err),
            (12, 4) => sift_check_drain(a.p0, a.n1, a.p1, a.p2, err),
            (12, 5) => sift_check_rows_scanned(a.p0.cast(), a.u0),
            (12, 6) => sift_check_groups_out(a.p0.cast(), a.u0),
            (13, 0) => sift_check_store(a.u0, a.b0, (&raw mut a.p0).cast(), err),
            (13, 1) => sift_check_input(a.u0, a.b0, a.p0.cast(), err),
            (13, 2) => sift_check_estate((&raw mut a.p0).cast(), (&raw mut a.p1).cast(), err),
            (13, 3) => try_test(err, || {
                sift_pg_base::pg::mcxt_switch(a.p1.cast());
                sift_pg_base::pg::externs::FreeExecutorState(a.p0.cast());
            }),
            (13, 4) => sift_check_qual(a.u0, a.i0, a.n1, a.p0.cast(), a.p1.cast(), &mut a.b0, err),
            (13, 5) => sift_check_bind(a.p0.cast(), a.p1.cast(), err),
            (14, 0) => sift_check_connect(err),
            (14, 1) => sift_check_disconnect(err),
            (14, 2) => sift_check_hooks(a.b0, err),
            (14, 3) => sift_check_restore(err),
            (14, 4) => sift_check_execute(a.p0.cast(), &mut a.u0, &mut a.n1, err),
            (14, 5) => sift_check_value(a.u0, a.n1, (&raw mut a.p0).cast(), err),
            (14, 6) => sift_check_rls(a.p0.cast(), &mut a.b0, err),
            (14, 7) => sift_check_rows(
                a.u0,
                a.p0.cast(),
                a.p1.cast(),
                a.p2.cast(),
                (&raw mut a.p3).cast(),
                &mut a.n1,
                (&raw mut a.p1).cast(),
                &mut a.u1,
                err,
            ),
            (14, 8) => {
                sift_check_attribute(a.p0.cast(), a.n1, a.p1.cast(), &mut a.b0, &mut a.u0, err)
            }
            (14, 9) => sift_check_filter(
                a.u0,
                a.p0.cast(),
                a.u1,
                a.b0,
                a.p1.cast(),
                a.p2.cast(),
                &mut a.n1,
                &mut a.b1,
                err,
            ),
            (14, 10) => sift_check_metadata(
                a.p0.cast(),
                a.n1,
                &mut a.u0,
                &mut a.i0,
                &mut a.i1,
                &mut a.b0,
            ),
            (14, 11) => try_test(err, || {
                a.p0 = sift_pg_base::pg::externs::get_rel_name(a.u0 as u32).cast();
            }),
            (14, 12) => try_test(err, || {
                a.u0 = u64::from(sift_pg_base::pg::externs::get_atttype(
                    a.u0 as u32,
                    a.n1 as i16,
                ));
            }),
            (14, 13) => {
                sift_check_upper(a.n1, a.p0.cast(), a.i0, a.p1.cast(), a.p2.cast(), a.p3, err)
            }
            (14, 14) => sift_check_rel(
                a.n1,
                a.p0.cast(),
                a.p1.cast(),
                a.p2.cast(),
                a.u0,
                &mut a.i0,
                &mut a.i1,
                &mut a.f0,
                &mut a.f1,
                &mut a.b0,
                &mut a.b1,
                err,
            ),
            (14, 15) => sift_check_guards(&mut a.n1, err),
            _ => unreachable!(),
        }
    };
    if st.is_ok() { Ok(()) } else { Err(st) }
}
