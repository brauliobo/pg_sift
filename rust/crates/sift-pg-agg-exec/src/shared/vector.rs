use crate::shared::pg_host::CTgvIo;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    fn sift_vx_inspect(
        node: *mut c_void,
        kind: *mut i64,
        detail: *mut i64,
        att: *mut i64,
        typid: *mut u64,
        base: *mut u64,
        result: *mut u64,
        coll: *mut u64,
        value: *mut u64,
        flag: *mut bool,
        catalog: *mut bool,
        args: *mut *mut c_void,
        arg: *mut *mut c_void,
        fallback: *mut *mut c_void,
        name: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_index(input: *mut c_void, ix: *mut c_void) -> SiftStatus;
    fn sift_vx_relation(input: *mut c_void, idx: *mut c_void) -> SiftStatus;
    fn sift_vx_table(input: *mut c_void, rel: *mut c_void) -> SiftStatus;
    fn sift_vx_var(
        var: *mut c_void,
        att: *mut i64,
        typmod: *mut i64,
        typid: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_holds(input: *mut c_void, att: i64, cls: u64, ok: *mut bool) -> SiftStatus;
    fn sift_vx_copy(
        ctx: *mut c_void,
        value: u64,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_pattern(
        ctx: *mut c_void,
        data: *mut c_void,
        len: u64,
        icase: bool,
        result: *mut *mut c_void,
        flags: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_numeric_copy(
        ctx: *mut c_void,
        value: u64,
        result: *mut u64,
        nan: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_scale(
        value: u64,
        special: *mut bool,
        factor: i64,
        scale: *mut i64,
        result: *mut i64,
        failed: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_text(
        value: u64,
        data: *mut *mut c_void,
        len: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_param(
        param: *mut c_void,
        params: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        found: *mut bool,
        null_out: *mut bool,
        value: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_zone(
        ctx: *mut c_void,
        name: *mut c_void,
        named: bool,
        found: *mut bool,
        utc: *mut bool,
        zone: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_date(
        expr: *mut c_void,
        unwrap: bool,
        typid: *mut u64,
        arg: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_constant(
        expr: *mut c_void,
        found: *mut bool,
        value: *mut u64,
        isnull: *mut bool,
    ) -> SiftStatus;
    fn sift_vx_nth(list: *mut c_void, index: i64, item: *mut *mut c_void) -> SiftStatus;
    fn sift_vx_when(
        list: *mut c_void,
        index: i64,
        expr: *mut *mut c_void,
        result: *mut *mut c_void,
    ) -> SiftStatus;
    fn sift_vx_array(
        expr: *mut c_void,
        limit: i64,
        isnull: *mut bool,
        typid: *mut u64,
        large: *mut bool,
        count: *mut i64,
        values: *mut *mut c_void,
        flags: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_bounds(
        ctx: *mut c_void,
        expr: *mut c_void,
        params: *mut c_void,
        result: *mut c_void,
        rel: u64,
        input: u64,
        added: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_cstring(
        expr: *mut c_void,
        ok: *mut bool,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_collation(
        oid: u64,
        binary: *mut bool,
        deterministic: *mut bool,
        ctype: *mut bool,
        ascii: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_type(e: *mut c_void, typid: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_vx_function(f: *mut c_void, coll: *mut u64, variadic: *mut bool) -> SiftStatus;
    fn sift_vx_elements(list: *mut c_void, count: i64, items: *mut *mut c_void) -> SiftStatus;
    fn sift_vx_literal(
        expr: *mut c_void,
        mode: i64,
        kind: *mut i64,
        typid: *mut u64,
        len: *mut u64,
        found: *mut bool,
        arg: *mut *mut c_void,
        value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_length(list: *mut c_void, count: *mut i64) -> SiftStatus;
    fn sift_vx_add(set: *mut c_void, value: u64, scale: i64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_vx_filter(
        ctx: *mut c_void,
        prog: *mut c_void,
        cols: *mut c_void,
        masks: *mut c_void,
        mask: *mut c_void,
        count: u64,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_order(
        ctx: *mut c_void,
        plan: *mut c_void,
        slot: *mut c_void,
        states: *mut c_void,
        desc: *mut *mut c_void,
        input: *mut *mut c_void,
        minimal: *mut u64,
        context: *mut u64,
        count: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_step(
        ctx: *mut c_void,
        src: *mut c_void,
        dest: *mut c_void,
        context: *mut c_void,
        states: *mut c_void,
        group: *mut c_void,
        attrs: i64,
        orders: i64,
        grouped: bool,
        next: u64,
        result: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_slot(
        src: *mut c_void,
        dest: *mut c_void,
        count: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_end(
        sweep: *mut c_void,
        input: *mut c_void,
        output: *mut c_void,
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_spread(
        scan: *mut c_void,
        att: i64,
        freq: *mut f64,
        distinct: *mut f64,
        found: *mut bool,
        rows: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_meta(src: *mut c_void, indexed: *mut bool, limit: *mut f64) -> SiftStatus;
    fn sift_vx_next(
        sweep: *mut c_void,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_done(
        sweep: *mut c_void,
        group: *mut c_void,
        spills: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_begin(
        handle: *mut *mut c_void,
        src: *mut c_void,
        snapshot: *mut sift_abi::HostSnap,
        stats: *mut c_void,
        desc: *mut c_void,
        key: *mut c_void,
        oid: u64,
        first: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_vx_explain(
        es: *mut sift_abi::PgExplainState,
        analyze: *mut bool,
        text_format: *mut bool,
        verbose: *mut bool,
    ) -> SiftStatus;
}
#[inline]
pub unsafe fn vector_leaf(op: u32, io: &mut CTgvIo, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let [p0, p1, p2, p3, p4, p5, ..] = &mut (*io).p;
        let [u0, u1, u2, u3, u4, ..] = &mut (*io).u;
        let [i0, i1, i2, ..] = &mut (*io).i;
        let [b0, b1, b2, b3, ..] = &mut (*io).b;
        let [f0, f1, ..] = &mut (*io).f;

        match (op, *i0) {
            (1, _) => sift_vx_inspect(
                *p0, i0, i1, i2, u0, u1, u2, u3, u4, b0, b1, p1, p2, p3, p4, err,
            ),
            (2, 0) => sift_vx_index(*p0, *p1),
            (2, 1) => sift_vx_relation(*p0, *p1),
            (2, _) => sift_vx_table(*p0, *p1),
            (3, _) => sift_vx_var(*p0, i0, i1, u0, err),
            (4, _) => sift_vx_holds(*p0, *i0, *u0, b0),
            (5, _) => sift_vx_copy(*p0, *u0, u1, err),
            (18, _) => sift_vx_pattern(*p0, *p1, *u0, *b1, p2, i0, err),
            (30, _) => sift_vx_numeric_copy(*p0, *u0, u1, b0, err),
            (6, _) => sift_vx_scale(*u0, b0, *i0, i1, i2, b1, err),
            (7, _) => sift_vx_text(*u0, p0, u1, err),
            (8, _) => sift_vx_param(*p0, *p1, (*p2).cast(), b0, b1, u0, err),
            (9, _) => sift_vx_zone(*p0, *p1, *b0, b1, b2, p2, err),
            (10, _) => sift_vx_date(*p0, *b0, u0, p1, err),
            (11, _) => sift_vx_constant(*p0, b0, u0, b1),
            (12, _) => sift_vx_nth(*p0, *i0, p1),
            (13, _) => sift_vx_when(*p0, *i0, p1, p2),
            (14, _) => sift_vx_array(*p0, *i0, b0, u0, b1, i1, p1, p2, err),
            (15, _) => sift_vx_bounds(*p0, *p1, *p2, *p3, *u0, *u1, b0, err),
            (16, _) => sift_vx_cstring(*p0, b0, p1, err),
            (17, _) => sift_vx_collation(*u0, b0, b1, b2, b3, err),
            (19, 0) => sift_vx_type(*p0, u0, err),
            (19, 2) => sift_vx_function(*p0, u0, b0),
            (19, 3) => sift_vx_elements(*p0, *i1, p1),
            (19, _) => sift_vx_literal(*p0, *i0, i1, u0, u1, b0, p1, p2, err),
            (20, _) => sift_vx_length(*p0, i0),
            (21, _) => sift_vx_add(*p0, *u0, *i0, err),
            (22, _) => sift_vx_filter(*p0, *p1, *p2, *p3, *p4, *u0, u1, err),
            (23, _) => sift_vx_order(*p0, *p1, *p2, *p3, p4, p5, u0, u1, i0, err),
            (24, _) => sift_vx_step(*p0, *p1, *p2, *p3, *p4, *p5, *i0, *i1, *b0, *u0, b1, err),
            (25, _) => sift_vx_slot(*p0, *p1, *i0, err),
            (26, _) => sift_vx_end(*p0, *p1, *p2, *p3, err),
            (27, _) => sift_vx_spread(*p0, *i0, f0, f1, b0, u0, err),
            (28, 0) => sift_vx_meta(*p0, b0, f0),
            (28, 1) => sift_vx_next(*p0, p1, err),
            (28, 2) => sift_vx_done(*p0, *p1, u0, err),
            (28, _) => sift_vx_begin(p0, *p1, (*p2).cast(), *p3, *p4, *p5, *u0, *b0, err),
            (29, _) => sift_vx_explain((*p0).cast(), b0, b1, b2),
            _ => unreachable!(),
        }
    }
}
