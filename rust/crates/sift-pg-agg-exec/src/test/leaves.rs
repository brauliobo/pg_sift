use super::pg_host::{SiftTestPgArgs, TestResult};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    fn sift_check_arg(
        fc: *mut c_void,
        index: i32,
        count: *mut i32,
        isnull: *mut bool,
        value: *mut u64,
    ) -> SiftStatus;
    fn sift_check_cstring(value: u64, result: *mut *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_check_text(str: *mut c_void, result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_unpack(
        value: u64,
        element: i32,
        values: *mut *mut c_void,
        nulls: *mut *mut c_void,
        count: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_srf(
        fc: *mut c_void,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_put(
        set: *mut c_void,
        values: *mut c_void,
        nulls: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_record(
        fc: *mut c_void,
        values: *mut c_void,
        nulls: *mut c_void,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_array(
        values: *mut c_void,
        nulls: *mut c_void,
        count: i32,
        oid: i32,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_numeric(value: u64, result: *mut *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_check_timestamp(
        value: u64,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_timestamptz(
        value: u64,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_float(value: f64, result: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_output(
        oid: i32,
        value: u64,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_exists(
        value: u64,
        str: *mut c_void,
        result: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_nan(value: u64, result: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_divide(
        value: i64,
        scale: i32,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_scale(
        value: u64,
        scale: i32,
        result: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_output_info(oid: i32, result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_float4(value: f64, result: *mut u64) -> SiftStatus;
    fn sift_check_interrupt(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_check_error(
        code: i32,
        message: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_alloc(
        size: u64,
        alignment: u64,
        zero: bool,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_context(result: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_delete(ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_switch(ctx: *mut c_void, old: *mut *mut c_void) -> SiftStatus;
    fn sift_check_memory(size: *mut i64) -> SiftStatus;
    fn sift_check_zone(result: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_current(ctx: *mut *mut c_void) -> SiftStatus;
    fn sift_check_explain(
        verbose: bool,
        json: bool,
        stats: *mut c_void,
        count: i32,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_workers(
        input: *mut c_void,
        rows: f64,
        parallel: bool,
        force: bool,
        max_workers: i32,
        workers: *mut i32,
        startup: *mut f64,
        total: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_group(
        spec: *mut c_void,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_eval(
        prog: *mut c_void,
        input: *mut c_void,
        mask: *mut c_void,
        count: i32,
        out: *mut c_void,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_free(ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_launch(
        workers: i32,
        coord_size: u64,
        bytes: u64,
        chunks: u64,
        parts: i64,
        batch: i64,
        data: *mut c_void,
        context: *mut *mut c_void,
        shared: *mut *mut c_void,
        queues: *mut *mut c_void,
        launched: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_finish(
        ctx: *mut c_void,
        coord: *mut c_void,
        rows: *mut u64,
        groups: *mut u64,
        chunks: *mut u64,
        parts: *mut i64,
        spills: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_attach(
        seg: *mut c_void,
        toc: *mut c_void,
        coord: *mut *mut c_void,
        data: *mut *mut c_void,
        queue: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_detach(queue: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_drain(
        queues: *mut c_void,
        workers: i32,
        consume: *mut c_void,
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_rows_scanned(coord: *mut c_void, count: u64) -> SiftStatus;
    fn sift_check_groups_out(coord: *mut c_void, count: u64) -> SiftStatus;
    fn sift_check_store(
        oid: u64,
        table: bool,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_input(
        oid: u64,
        table: bool,
        input: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_estate(
        result: *mut *mut c_void,
        old: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_close(es: *mut c_void, old: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_qual(
        oid: u64,
        value: i64,
        att: i32,
        input: *mut c_void,
        expr: *mut c_void,
        result: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_bind(input: *mut c_void, es: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_connect(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_disconnect(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_hooks(ops: *mut c_void, remove: bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_restore(ops: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_execute(
        sql: *mut c_void,
        rows: *mut u64,
        cols: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_value(
        row: u64,
        col: i32,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_rls(sql: *mut c_void, result: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_rows(
        oid: u64,
        ctx: *mut c_void,
        es: *mut c_void,
        atts: *mut c_void,
        desc: *mut *mut c_void,
        count: *mut i32,
        result: *mut *mut c_void,
        length: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_attribute(
        tuple: *mut c_void,
        att: i32,
        desc: *mut c_void,
        isnull: *mut bool,
        value: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_filter(
        oid: u64,
        sql: *mut c_void,
        value: u64,
        isnull: bool,
        input: *mut c_void,
        expr: *mut c_void,
        att: *mut i32,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_metadata(
        desc: *mut c_void,
        att: i32,
        oid: *mut u64,
        typmod: *mut i64,
        length: *mut i64,
        byval: *mut bool,
    ) -> SiftStatus;
    fn sift_check_name(oid: u64, result: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_type(oid: u64, att: i32, result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_check_upper(
        mask: i32,
        root: *mut c_void,
        stage: i64,
        input: *mut c_void,
        output: *mut c_void,
        extra: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_rel(
        mask: i32,
        root: *mut c_void,
        rel: *mut c_void,
        rte: *mut c_void,
        id: u64,
        view: *mut c_void,
        preds: *mut i64,
        rest: *mut i64,
        before: *mut f64,
        after: *mut f64,
        ok: *mut bool,
        found: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_check_guards(result: *mut i32, err: *mut SiftErrBuf) -> SiftStatus;
}
#[inline]
pub fn pg_op(op: u32, a: &mut SiftTestPgArgs, err: *mut SiftErrBuf) -> TestResult<()> {
    // SAFETY: The test fixture owns the arguments and the error buffer for each call.
    let st = unsafe {
        match (op, a.n0) {
            (1, _) => sift_check_arg(a.p0, a.n0, &mut a.n1, &mut a.b0, &mut a.u0),
            (2, 0) => sift_check_cstring(a.u0, &mut a.p0, err),
            (2, _) => sift_check_text(a.p0, &mut a.u0, err),
            (3, _) => sift_check_unpack(a.u0, a.n0, &mut a.p0, &mut a.p1, &mut a.n1, err),
            (4, _) => sift_check_srf(a.p0, &mut a.p1, err),
            (5, _) => sift_check_put(a.p0, a.p1, a.p2, err),
            (6, _) => sift_check_record(a.p0, a.p1, a.p2, &mut a.u0, err),
            (7, _) => sift_check_array(a.p0, a.p1, a.n0, a.n1, &mut a.u0, err),
            (8, 0) => sift_check_numeric(a.u0, &mut a.p0, err),
            (8, 1) => sift_check_timestamp(a.u0, &mut a.p0, err),
            (8, 2) => sift_check_timestamptz(a.u0, &mut a.p0, err),
            (8, 3) => sift_check_float(a.f0, &mut a.p0, err),
            (8, 4) => sift_check_output(a.n1, a.u0, &mut a.p0, err),
            (8, 5) => sift_check_exists(a.u0, a.p1, &mut a.b0, err),
            (8, 6) => sift_check_nan(a.u0, &mut a.b0, err),
            (8, 7) => sift_check_divide(a.i0, a.n1, &mut a.u0, err),
            (8, 8) => sift_check_scale(a.u0, a.n1, &mut a.i0, err),
            (8, 10) => sift_check_output_info(a.n1, &mut a.u0, err),
            (8, _) => sift_check_float4(a.f0, &mut a.u0),
            (9, 0) => sift_check_interrupt(err),
            (9, 1) => sift_check_error(a.n1, a.p0, err),
            (9, 2) => sift_check_alloc(a.u0, a.u1, a.b0, &mut a.p0, err),
            (9, 3) => sift_check_context(&mut a.p0, err),
            (9, 4) => sift_check_delete(a.p0, err),
            (9, 5) => sift_check_switch(a.p0, &mut a.p1),
            (9, 6) => sift_check_memory(&mut a.i0),
            (9, 7) => sift_check_zone(&mut a.p0, err),
            (9, _) => sift_check_current(&mut a.p0),
            (10, _) => sift_check_explain(a.b1, a.b0, a.p0, a.n0, &mut a.p1, err),
            (11, 0) => sift_check_workers(
                a.p0, a.f0, a.b0, a.b1, a.n1, &mut a.n1, &mut a.f0, &mut a.f1, err,
            ),
            (11, 1) => sift_check_group(a.p0, &mut a.p1, err),
            (11, 2) => sift_check_eval(a.p0, a.p1, a.p2, a.n1, a.p3, &mut a.p0, err),
            (11, 3) => sift_check_free(a.p0, err),
            (12, 0) => sift_check_launch(
                a.n1, a.u0, a.u1, a.u2, a.i0, a.i1, a.p0, &mut a.p1, &mut a.p2, &mut a.p3,
                &mut a.n1, err,
            ),
            (12, 1) => sift_check_finish(
                a.p1, a.p2, &mut a.u0, &mut a.u1, &mut a.u2, &mut a.i0, &mut a.i1, err,
            ),
            (12, 2) => sift_check_attach(a.p0, a.p1, &mut a.p2, &mut a.p3, &mut a.u0, err),
            (12, 3) => sift_check_detach(a.u0, err),
            (12, 4) => sift_check_drain(a.p0, a.n1, a.p1, a.p2, err),
            (12, 5) => sift_check_rows_scanned(a.p0, a.u0),
            (12, 6) => sift_check_groups_out(a.p0, a.u0),
            (13, 0) => sift_check_store(a.u0, a.b0, &mut a.p0, err),
            (13, 1) => sift_check_input(a.u0, a.b0, a.p0, err),
            (13, 2) => sift_check_estate(&mut a.p0, &mut a.p1, err),
            (13, 3) => sift_check_close(a.p0, a.p1, err),
            (13, 4) => sift_check_qual(a.u0, a.i0, a.n1, a.p0, a.p1, &mut a.b0, err),
            (13, 5) => sift_check_bind(a.p0, a.p1, err),
            (14, 0) => sift_check_connect(err),
            (14, 1) => sift_check_disconnect(err),
            (14, 2) => sift_check_hooks(a.p0, a.b0, err),
            (14, 3) => sift_check_restore(a.p0, err),
            (14, 4) => sift_check_execute(a.p0, &mut a.u0, &mut a.n1, err),
            (14, 5) => sift_check_value(a.u0, a.n1, &mut a.p0, err),
            (14, 6) => sift_check_rls(a.p0, &mut a.b0, err),
            (14, 7) => sift_check_rows(
                a.u0, a.p0, a.p1, a.p2, &mut a.p3, &mut a.n1, &mut a.p1, &mut a.u1, err,
            ),
            (14, 8) => sift_check_attribute(a.p0, a.n1, a.p1, &mut a.b0, &mut a.u0, err),
            (14, 9) => sift_check_filter(
                a.u0, a.p0, a.u1, a.b0, a.p1, a.p2, &mut a.n1, &mut a.b1, err,
            ),
            (14, 10) => sift_check_metadata(a.p0, a.n1, &mut a.u0, &mut a.i0, &mut a.i1, &mut a.b0),
            (14, 11) => sift_check_name(a.u0, &mut a.p0, err),
            (14, 12) => sift_check_type(a.u0, a.n1, &mut a.u0, err),
            (14, 13) => sift_check_upper(a.n1, a.p0, a.i0, a.p1, a.p2, a.p3, err),
            (14, 14) => sift_check_rel(
                a.n1, a.p0, a.p1, a.p2, a.u0, a.p3, &mut a.i0, &mut a.i1, &mut a.f0, &mut a.f1,
                &mut a.b0, &mut a.b1, err,
            ),
            (14, 15) => sift_check_guards(&mut a.n1, err),
            _ => unreachable!(),
        }
    };
    if st.is_ok() { Ok(()) } else { Err(st) }
}
