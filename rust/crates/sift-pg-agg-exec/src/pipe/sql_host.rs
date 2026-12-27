use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::c_try;
use core::ffi::c_void;
use sift_host::SiftError;

unsafe extern "C" {
    fn sift_sql_pg_share(index: i64, amount: i64);
    fn sift_sql_pg_refusal(index: i64, limit: i64);
    fn sift_sql_pg_reset();
    fn sift_sql_pg_prepare(
        fcinfo: *mut sift_abi::HostCallInfo,
        local: bool,
        allowed: *mut bool,
        stats: *mut *mut c_void,
        reason: *mut *mut c_void,
        count: *mut i64,
        refused: *mut i64,
        limits: *mut u64,
    );
    fn sift_sql_pg_stat(
        t: *mut c_void,
        index: i64,
        local: bool,
        name: *mut *mut c_void,
        value: *mut i64,
    );
    fn sift_sql_pg_refused(t: *mut c_void, index: i64, value: *mut i64);
    fn sift_sql_pg_limit(
        t: *mut c_void,
        index: i64,
        local: bool,
        name: *mut *mut c_void,
        value: *mut i64,
    );
    fn sift_sql_pg_row(fcinfo: *mut sift_abi::HostCallInfo, name: *mut c_void, count: i64);
    fn sift_sql_pg_suggest(
        fcinfo: *mut sift_abi::HostCallInfo,
        name: *mut c_void,
        count: i64,
        index: u64,
        rel: u64,
        bytes: i64,
        ddl: *mut c_void,
    );
    fn sift_sql_pg_miss(
        fcinfo: *mut sift_abi::HostCallInfo,
        name: *mut c_void,
        count: i64,
        rel: u64,
        exact: bool,
        bytes: i64,
    );
    fn sift_sql_pg_context(
        fcinfo: *mut sift_abi::HostCallInfo,
        ctx: *mut *mut c_void,
        aggregate: *mut bool,
    );
    fn sift_sql_pg_hash_init(
        fcinfo: *mut sift_abi::HostCallInfo,
        kind: i64,
        typid: u64,
        collid: u64,
        result: *mut *mut c_void,
        reason: *mut *mut c_void,
        ok: *mut bool,
    );
    fn sift_sql_pg_hash_info(
        fcinfo: *mut sift_abi::HostCallInfo,
        result: *mut *mut c_void,
        kind: *mut i64,
        typid: *mut u64,
        collid: *mut u64,
        missing: *mut bool,
        deterministic: *mut bool,
    );
    fn sift_sql_pg_text(value: u64, bytes: *mut *mut c_void, size: *mut u64);
    fn sift_sql_pg_uuid(value: u64, bytes: *mut *mut c_void);
    fn sift_sql_pg_encode(fcinfo: *mut sift_abi::HostCallInfo, value: *mut u64);
    fn sift_sql_pg_decode(
        fcinfo: *mut sift_abi::HostCallInfo,
        bytes: *mut *mut c_void,
        size: *mut u64,
    );
    fn sift_sql_pg_reference(refs: *mut c_void, index: i64, count: *mut i64, flags: *mut u64);
    fn sift_sql_pg_vector(agg: *mut c_void, count: *mut i64, typid: *mut u64, flags: *mut u64);
    fn sift_sql_pg_argument(
        fcinfo: *mut sift_abi::HostCallInfo,
        index: i64,
        isnull: *mut bool,
        value: *mut u64,
    );
    fn sift_sql_pg_owned(rel: *mut c_void, owned: *mut bool);
    fn sift_sql_pg_sort(
        root: *mut c_void,
        key: *mut c_void,
        expr: *mut *mut c_void,
        eq: *mut u64,
        desc: *mut bool,
        nulls: *mut bool,
    );
    fn sift_sql_pg_groups(root: *mut c_void, groups: *mut *mut c_void, enabled: *mut bool);
    fn sift_sql_pg_bin(
        input: *mut c_void,
        f: *mut c_void,
        kind: *mut i64,
        slot: *mut i64,
        time: *mut u64,
        calendar: *mut u64,
        origin: *mut u64,
        stride_null: *mut bool,
        origin_null: *mut bool,
        detail: *mut *mut c_void,
    );
    fn sift_sql_pg_variable(
        input: *mut c_void,
        node: *mut c_void,
        valid: *mut bool,
        slot: *mut i64,
    );
    fn sift_sql_pg_aggregate(
        agg: *mut c_void,
        input: *mut c_void,
        name: *mut *mut c_void,
        filter: *mut *mut c_void,
        valid: *mut bool,
        star: *mut bool,
        typid: *mut u64,
        count: *mut i64,
        slot: *mut i64,
    );
    fn sift_sql_pg_targets(
        rel: *mut c_void,
        out: *mut c_void,
        ex: *mut c_void,
        keys: *mut sift_abi::PgList,
        oid: u64,
        is_tbl: bool,
        valid: *mut bool,
        result: *mut *mut c_void,
        clauses: *mut *mut c_void,
        target: *mut *mut c_void,
    );
    fn sift_sql_pg_cost(
        r: *mut c_void,
        rel: *mut c_void,
        src: *mut c_void,
        sp: *mut c_void,
        input: *mut c_void,
        ql: *mut c_void,
        tl: *mut c_void,
        c: *mut f64,
        view: *mut c_void,
        ex: *mut c_void,
        keys: *mut c_void,
        valid: *mut bool,
        parallel: *mut bool,
        exact: *mut f64,
    );
    fn sift_sql_pg_path(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut c_void,
        list: *mut c_void,
        startup: f64,
        total: f64,
        groups: f64,
        parallel: bool,
    );
    fn sift_sql_pg_plan(
        root: *mut sift_abi::HostPlannerInfo,
        best: *mut c_void,
        target: *mut c_void,
        plan: *mut *mut c_void,
    );
    fn sift_sql_pg_state(state: *mut c_void, rs: *mut *mut c_void);
    fn sift_sql_pg_private(
        cs: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        ctx: *mut *mut c_void,
        list: *mut *mut c_void,
    );
    fn sift_sql_pg_fifo(cs: *mut c_void, rs: *mut c_void, fifo: *mut c_void, ctx: *mut c_void);
    fn sift_sql_pg_open(
        cx: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        sp: *mut c_void,
        input: *mut c_void,
        quals: *mut sift_abi::PgList,
        old: *mut c_void,
        source: *mut *mut c_void,
        filters: *mut *mut c_void,
    );
    fn sift_sql_pg_target(entry: *mut c_void, expr: *mut *mut c_void, agg: *mut bool);
    fn sift_sql_pg_init(
        stream: *mut c_void,
        emit: *mut c_void,
        next: *mut c_void,
        arg: *mut c_void,
        source: *mut c_void,
        keys: i64,
        values: i64,
        ctx: *mut c_void,
    );
    fn sift_sql_pg_get(cs: *mut c_void, fifo: *mut c_void, slot: *mut *mut c_void);
    fn sift_sql_pg_rescan(cs: *mut c_void, fifo: *mut c_void);
    fn sift_sql_pg_explain(
        list: *mut c_void,
        es: *mut sift_abi::PgExplainState,
        analyze: bool,
        groups: u64,
    );
    fn sift_sql_pg_filter(
        ctx: *mut c_void,
        quals: *mut c_void,
        batch: *mut c_void,
        out: *mut u64,
        index: i64,
    );
    fn sift_sql_pg_put(
        cs: *mut c_void,
        ctx: *mut c_void,
        fifo: *mut c_void,
        values: *mut sift_abi::PgList,
        nulls: *mut c_void,
        emit: bool,
    );
    fn sift_sql_pg_average(lo: u64, hi: i64, scale: i64, count: u64, result: *mut u64);
    fn sift_sql_pg_key(typid: u64, value: i64, result: *mut u64);
}
#[inline]
pub fn execute(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    // SAFETY: The SQL and streaming callers supply live planner or executor objects.
    unsafe {
        match op {
            1 => c_try(|| sift_sql_pg_share(a.i0, a.i1))?,
            2 => c_try(|| sift_sql_pg_refusal(a.i0, a.i1))?,
            3 => sift_sql_pg_reset(),
            4 => c_try(|| {
                sift_sql_pg_prepare(
                    a.p0.cast(),
                    a.b0,
                    &mut a.b0,
                    &mut a.p0,
                    &mut a.p1,
                    &mut a.i0,
                    &mut a.i1,
                    &mut a.u0,
                )
            })?,
            5 => sift_sql_pg_stat(a.p0, a.i0, a.b0, &mut a.p1, &mut a.i1),
            6 => sift_sql_pg_refused(a.p0, a.i0, &mut a.i1),
            7 => sift_sql_pg_limit(a.p0, a.i0, a.b0, &mut a.p1, &mut a.i1),
            8 => c_try(|| sift_sql_pg_row(a.p0.cast(), a.p1, a.i0))?,
            10 => c_try(|| sift_sql_pg_suggest(a.p0.cast(), a.p1, a.i0, a.u0, a.u1, a.i1, a.p2))?,
            11 => c_try(|| sift_sql_pg_miss(a.p0.cast(), a.p1, a.i0, a.u0, a.b0, a.i1))?,
            12 => sift_sql_pg_context(a.p0.cast(), &mut a.p1, &mut a.b0),
            13 if a.b0 => c_try(|| {
                sift_sql_pg_hash_init(
                    a.p0.cast(),
                    a.i0,
                    a.u0,
                    a.u1,
                    &mut a.p1,
                    &mut a.p2,
                    &mut a.b0,
                )
            })?,
            13 => c_try(|| {
                sift_sql_pg_hash_info(
                    a.p0.cast(),
                    &mut a.p1,
                    &mut a.i0,
                    &mut a.u0,
                    &mut a.u1,
                    &mut a.b0,
                    &mut a.b1,
                )
            })?,
            15 => c_try(|| sift_sql_pg_text(a.u0, &mut a.p0, &mut a.u0))?,
            16 => sift_sql_pg_uuid(a.u0, &mut a.p0),
            17 => c_try(|| sift_sql_pg_encode(a.p0.cast(), &mut a.u0))?,
            18 => c_try(|| sift_sql_pg_decode(a.p0.cast(), &mut a.p1, &mut a.u0))?,
            20 => c_try(|| sift_sql_pg_reference(a.p0, a.i0, &mut a.i0, &mut a.u0))?,
            21 => c_try(|| sift_sql_pg_vector(a.p0, &mut a.i0, &mut a.u0, &mut a.u1))?,
            22 => sift_sql_pg_argument(a.p0.cast(), a.i0, &mut a.b0, &mut a.u0),
            50 if a.u0 >= 5 => c_try(|| sift_sql_pg_owned(a.p0, &mut a.b0))?,
            50 if a.u0 == 1 => {
                c_try(|| sift_sql_pg_sort(a.p0, a.p1, &mut a.p0, &mut a.u0, &mut a.b0, &mut a.b1))?
            }
            50 => sift_sql_pg_groups(a.p0, &mut a.p0, &mut a.b0),
            53 => c_try(|| {
                sift_sql_pg_bin(
                    a.p0, a.p1, &mut a.i0, &mut a.i1, &mut a.u0, &mut a.u1, &mut a.u2, &mut a.b0,
                    &mut a.b1, &mut a.p2,
                )
            })?,
            54 if a.u0 == 1 => c_try(|| sift_sql_pg_variable(a.p0, a.p1, &mut a.b0, &mut a.i0))?,
            54 => c_try(|| {
                sift_sql_pg_aggregate(
                    a.p0, a.p1, &mut a.p0, &mut a.p1, &mut a.b0, &mut a.b1, &mut a.u0, &mut a.i0,
                    &mut a.i1,
                )
            })?,
            55 => c_try(|| {
                sift_sql_pg_targets(
                    a.p0,
                    a.p1,
                    a.p2,
                    a.p3.cast(),
                    a.u0,
                    a.b0,
                    &mut a.b0,
                    &mut a.p0,
                    &mut a.p1,
                    &mut a.p2,
                )
            })?,
            56 => c_try(|| {
                sift_sql_pg_cost(
                    a.p0,
                    a.p1,
                    a.p2,
                    a.p3,
                    a.p4,
                    a.u0 as *mut c_void,
                    a.u1 as *mut c_void,
                    a.u2 as *mut f64,
                    a.i0 as *mut c_void,
                    a.i1 as *mut c_void,
                    a.d0.to_bits() as *mut c_void,
                    &mut a.b0,
                    &mut a.b1,
                    &mut a.d0,
                )
            })?,
            57 => c_try(|| {
                sift_sql_pg_path(
                    a.p0.cast(),
                    a.p1,
                    a.p2,
                    a.d0,
                    a.d1,
                    f64::from_bits(a.u0),
                    a.b1,
                )
            })?,
            58 => c_try(|| sift_sql_pg_plan(a.p0.cast(), a.p1, a.p2, &mut a.p0))?,
            59 if a.u0 == 0 => sift_sql_pg_state(a.p0, &mut a.p1),
            59 if a.u0 == 1 => sift_sql_pg_private(a.p0, a.p1.cast(), &mut a.p0, &mut a.p1),
            59 if a.u0 == 2 => c_try(|| sift_sql_pg_fifo(a.p0, a.p1, a.p2, a.p3))?,
            59 if a.u0 == 4 => c_try(|| {
                sift_sql_pg_open(
                    a.p0,
                    a.p1.cast(),
                    a.p2,
                    a.p3,
                    a.p4.cast(),
                    a.u1 as *mut c_void,
                    &mut a.p0,
                    &mut a.p1,
                )
            })?,
            59 if a.u0 == 5 => sift_sql_pg_target(a.p0, &mut a.p0, &mut a.b0),
            59 => c_try(|| {
                sift_sql_pg_init(
                    a.p0,
                    a.p1,
                    a.p2,
                    a.p3,
                    a.p4,
                    a.i0,
                    a.i1,
                    a.u1 as *mut c_void,
                )
            })?,
            60 => c_try(|| sift_sql_pg_get(a.p0, a.p1, &mut a.p0))?,
            61 if a.u0 == 3 => c_try(|| sift_sql_pg_rescan(a.p0, a.p1))?,
            61 => c_try(|| sift_sql_pg_explain(a.p0, a.p1.cast(), a.b0, a.u1))?,
            62 => c_try(|| sift_sql_pg_filter(a.p0, a.p1, a.p2, a.p3.cast(), a.i0))?,
            63 if a.u0 == 2 => {
                c_try(|| sift_sql_pg_put(a.p0, a.p1, a.p2, a.p3.cast(), a.p4, a.b0))?
            }
            63 if a.u0 == 5 => c_try(|| sift_sql_pg_average(a.u1, a.i0, a.i1, a.u2, &mut a.u0))?,
            63 => c_try(|| sift_sql_pg_key(a.u1, a.i0, &mut a.u0))?,
            _ => {
                return Err(SiftError::Invariant {
                    msg: format!("unknown SQL operation {op}"),
                });
            }
        }
    }
    Ok(())
}
