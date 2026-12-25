//! Rust leaf wrappers & migrated CustomScanMethods (`sift_rs_scope_*`) for `f2_agg_pg_scope.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;

use crate::agg_plan_ffi::scope_plan_path_rt::CSiftScopeInputLayout;
use crate::f2_storage::cube::SiftScopeShapeC;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_BMS_OP, A_DATUM_OP, A_ERR_OP, A_FUNC_TZ_OP, A_LIST_OP, A_MCXT_CREATE, A_MEM_ALLOC,
    A_MEM_TRACKER, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE, A_STAT_PHASE, A_STR_NODE,
    A_TYPE_OP, F2AggLeafArgs, call_a, call_c, pg_bms_is_member, pg_list_len, pg_list_nth,
    pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};
use crate::r3_f2as_ffi::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use crate::r3_f2su_ffi::Datum;
use crate::r3_f2su_ffi::scope_run::abi::{CScopeStateTail, SCOPE_COL_KEY, SCOPE_COL_MONTH};

const INT4_LESS_OP: u32 = 97;
const C_COLLATION_OID: u32 = 950;
const SIFT_SERVE_DELTA_CUBE: i32 = 1;
const SIFT_BUDGET_WORK_MEM: i32 = 0;

#[repr(C)]
struct CScopeShow {
    rel: *mut c_void,
    spec: *const c_void,
    key: *const c_void,
    nkeys: i64,
    fallback: *const c_char,
}

#[repr(C)]
struct F2sMergePgCtx {
    cx: *mut HostMemCtx,
    buffer: *mut HostMemCtx,
    grp_cx: *mut HostMemCtx,
    compare: *mut c_void,
    key_lt: u32,
    sort: *mut c_void,
    desc: *mut c_void,
    put: *mut c_void,
    get: *mut c_void,
}

// ---- Migrated CustomScanMethods for `Sift Scope Summary` (`f2_agg_pg_scope.c`) ----

unsafe fn scope_init_bounds(
    ps: *mut c_void,
    exprs: *const c_void,
    n: c_int,
    at: &mut c_int,
    out: *mut *mut *mut c_void,
    types: *mut *mut u32,
) {
    if n <= 0 {
        return;
    }
    let o_arr = unsafe {
        pg_mcxt_alloc(
            ptr::null_mut(),
            (n as usize) * size_of::<*mut c_void>(),
            0,
            false,
            ptr::null_mut(),
        )
    }
    .cast::<*mut c_void>();
    let t_arr = unsafe {
        pg_mcxt_alloc(
            ptr::null_mut(),
            (n as usize) * size_of::<u32>(),
            0,
            false,
            ptr::null_mut(),
        )
    }
    .cast::<u32>();
    unsafe {
        *out = o_arr;
        *types = t_arr;
    }
    for i in 0..n as usize {
        let e = unsafe { pg_list_nth(exprs, *at) };
        *at += 1;
        let ie = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 4, &[e, ps]) };
        let et = unsafe { F2AggLeafArgs::ws(3, 0).ps([e]).qa(A_NODE_UNPACK) };
        unsafe {
            *o_arr.add(i) = ie.p[0];
            *t_arr.add(i) = et.w[0];
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_begin(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
) {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    let (exprs, tlist, ps, cpriv) = (m.p[2], m.p[3], m.p[6], m.p[7]);
    let cplans = m.u[1] as usize as *mut c_void;
    // `cs = ps->plan` -> pass `node` or get `cs`: `sift_agg_scope_parts_kept` takes CustomScan*.
    // `PlanState.plan` is at offset 8 (NodeTag:4, pad:4, plan:8).
    let cs = unsafe { *ps.cast::<*mut c_void>().add(1) };
    let kp = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([0, eflags])
            .ps([cs, ps])
            .qc(201)
    };
    let kept = kp.p[0];
    let packed_list = unsafe { pg_list_nth(cpriv, 0) };
    let np = unsafe { pg_list_len(packed_list) };
    for idx in 0..np {
        if unsafe { pg_bms_is_member(idx, kept) } {
            let up = unsafe {
                crate::f2e_f2agg_ffi::leaf_bridge::qc(
                    201,
                    3,
                    1,
                    &[unsafe { pg_list_nth(packed_list, idx) }],
                )
            };
            let ap = unsafe {
                F2AggLeafArgs::ws(5, 0)
                    .ps([st.scopes, up.p[0]])
                    .qa(A_LIST_OP)
            };
            st.scopes = ap.p[0];
        }
    }
    st.spec = if !st.scopes.is_null() {
        unsafe { pg_list_nth(st.scopes, 0) }.cast()
    } else {
        let up = unsafe {
            crate::f2e_f2agg_ffi::leaf_bridge::qc(
                201,
                3,
                1,
                &[unsafe { pg_list_nth(packed_list, 0) }],
            )
        };
        up.p[0].cast()
    };
    let sp = unsafe { &*st.spec };
    let tl_len = unsafe { pg_list_len(tlist) };
    for i in 0..sp.ncols as usize {
        if unsafe { *sp.col.add(i) } == SCOPE_COL_KEY {
            st.emit_key = true;
        }
        if unsafe { *sp.col.add(i) } == SCOPE_COL_MONTH && (i as c_int) < tl_len {
            let te = unsafe { pg_list_nth(tlist, i as c_int) };
            // `TargetEntry.expr` is at offset 8 (Expr/NodeTag:4, pad:4, expr:8).
            let expr = unsafe { *te.cast::<*mut c_void>().add(1) };
            let gr = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 3, 2, &[expr]) };
            st.time_grain = gr.w[0];
        }
    }
    if !st.scopes.is_null() {
        let mut ro = F2AggLeafArgs::default().ws_arr([if sp.is_table { 0 } else { 1 }, sp.relid]);
        ro.s[0] = 1; // AccessShareLock
        unsafe { call_a(A_REL_OPEN_CLOSE, &mut ro, ptr::null_mut()) };
        st.rel = ro.p[0];
    }
    // `estate->es_query_cxt` via op 108 w=2 s=22
    let mut ei = F2AggLeafArgs::ws(2, 22).ps([estate]);
    unsafe { crate::f2e_f2agg_ffi::leaf_bridge::call_b(108, &mut ei, ptr::null_mut()) };
    let mc = unsafe {
        F2AggLeafArgs::default()
            .ps([ei.p[0], c"sift agg scope rows".as_ptr().cast_mut().cast()])
            .qa(A_MCXT_CREATE)
    };
    st.rcx = mc.p[0];
    st.nkeys = -1;
    st.dset1_meas = -1;
    if !st.rel.is_null() {
        let kt = unsafe {
            F2AggLeafArgs::default()
                .ws_arr([3, sp.key_type])
                .ss_arr([6])
                .qc(201)
        };
        if kt.b[0] {
            let km = unsafe {
                F2AggLeafArgs::default()
                    .ws_arr([3, sp.summary_oid])
                    .ss_arr([5, sp.ord])
                    .ps([st.rel])
                    .qc(201)
            };
            st.km = km.p[0];
        }
    }
    let mut cps: *mut c_void = ptr::null_mut();
    let ncp = unsafe { pg_list_len(cplans) };
    for idx in 0..ncp {
        let ci = unsafe {
            F2AggLeafArgs::default()
                .ws_arr([2])
                .ss_arr([0, eflags])
                .bs_arr([idx == 0 && sp.fallback_final])
                .ps([unsafe { pg_list_nth(cplans, idx) }, estate])
                .qc(201)
        };
        let ap = unsafe { F2AggLeafArgs::ws(5, 0).ps([cps, ci.p[0]]).qa(A_LIST_OP) };
        cps = ap.p[0];
    }
    let scps = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 3, 17, &[node, cps]) };

    let mut layout = CSiftScopeInputLayout::default();
    let ly = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([3, ncp, unsafe { pg_list_len(exprs) }])
            .ps([st.spec.cast(), (&raw mut layout).cast()])
            .qc(201)
    };

    if layout.expr_key >= 0 {
        let ke = unsafe { pg_list_nth(exprs, layout.expr_key) };
        let ie = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 4, &[ke, ps]) };
        st.key = ie.p[0];
        let et = unsafe { F2AggLeafArgs::ws(3, 0).ps([ke]).qa(A_NODE_UNPACK) };
        st.key_type = if sp.key_array {
            let el = unsafe { F2AggLeafArgs::default().ws_arr([1, et.w[0]]).qa(A_TYPE_OP) };
            el.w[0]
        } else {
            et.w[0]
        };
    }
    let mut ea = layout.expr_lo[0];
    unsafe {
        scope_init_bounds(
            ps,
            exprs,
            layout.expr_lo[1],
            &mut ea,
            &raw mut st.lo,
            &raw mut st.lo_type,
        );
        scope_init_bounds(
            ps,
            exprs,
            layout.expr_hi[1],
            &mut ea,
            &raw mut st.hi,
            &raw mut st.hi_type,
        );
    }
    if layout.expr_limit >= 0 {
        st.limit = unsafe {
            crate::f2e_f2agg_ffi::leaf_bridge::pg_init_expr_at(exprs, layout.expr_limit, ps)
        };
    }
    if layout.expr_offset >= 0 {
        st.offset = unsafe {
            crate::f2e_f2agg_ffi::leaf_bridge::pg_init_expr_at(exprs, layout.expr_offset, ps)
        };
    }
    if layout.expr_member_cover >= 0 {
        let e = unsafe { pg_list_nth(exprs, layout.expr_member_cover) };
        st.member_cover =
            unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 4, &[e, ps]).p[0] };
        let et = unsafe { F2AggLeafArgs::ws(3, 0).ps([e]).qa(A_NODE_UNPACK) };
        st.member_cover_type = et.w[0];
    }
    if sp.topk {
        let su = unsafe {
            crate::f2e_f2agg_ffi::leaf_bridge::qc(
                201,
                3,
                4,
                &[unsafe { pg_list_nth(cpriv, 1) }, estate],
            )
        };
        st.scan_spec = su.p[0].cast();
    }
}

unsafe extern "C" fn scope_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[ss]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    let slot = m.p[8];
    let cl = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 9, 22, &[slot]) };
    if !st.ts.is_null() {
        let gt = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 18, &[st.ts, st.ts_slot]) };
        if !gt.b[0] {
            return ptr::null_mut();
        }
        let cp = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 9, 17, &[slot, st.ts_slot]) };
        return cp.p[0];
    }
    if st.at >= st.nrows {
        return ptr::null_mut();
    }
    let sl = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 21, &[slot]) };
    let ncols = unsafe { (*st.spec).ncols } as usize;
    unsafe {
        ptr::copy_nonoverlapping(*st.vals.add(st.at as usize), sl.p[0].cast::<Datum>(), ncols);
        ptr::copy_nonoverlapping(*st.nulls.add(st.at as usize), sl.p[1].cast::<bool>(), ncols);
    }
    st.at += 1;
    let sv = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 9, 23, &[slot]) };
    sv.p[0]
}

unsafe extern "C" fn join_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[ss]) };
    let pn = unsafe {
        F2AggLeafArgs::ws(2, 1)
            .ps([unsafe { pg_list_nth(m.p[1], 0) }])
            .qc(201)
    };
    if pn.b[0] {
        return ptr::null_mut();
    }
    let cp = unsafe { F2AggLeafArgs::ws(9, 17).ps([m.p[8], pn.p[0]]).qc(200) };
    cp.p[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_exec(node: *mut c_void) -> *mut c_void {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    let old = unsafe { pg_mcxt_current() };
    if !st.started {
        let xc = unsafe {
            F2AggLeafArgs::ws(3, 8)
                .ps([
                    node,
                    if m.b[0] {
                        m.u[0] as usize as *mut c_void
                    } else {
                        ptr::null_mut()
                    },
                ])
                .qc(201)
        };
    }
    let slot = if !st.from_summary && unsafe { (*st.spec).fallback_final } {
        let pn = unsafe {
            F2AggLeafArgs::ws(2, 1)
                .ps([unsafe { pg_list_nth(m.p[1], 0) }])
                .qc(201)
        };
        if pn.b[0] {
            ptr::null_mut()
        } else {
            let cp = unsafe { F2AggLeafArgs::ws(9, 17).ps([m.p[9], pn.p[0]]).qc(200) };
            cp.p[0]
        }
    } else {
        let mut es = F2AggLeafArgs::ws(2, 20).ps([node]);
        es.p[1] = if st.from_summary {
            scope_next_cb as usize as *mut c_void
        } else {
            join_next_cb as usize as *mut c_void
        };
        unsafe { call_c(201, &mut es, ptr::null_mut()) };
        es.p[0]
    };
    unsafe { pg_mcxt_switch(old) };
    slot
}

unsafe fn scope_reset(st: &mut CScopeStateTail) {
    if !st.ts_slot.is_null() {
        let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 9, 16, &[st.ts_slot]) };
    }
    if !st.ts.is_null() {
        let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 19, &[st.ts]) };
    }
    if st.mt_init {
        let a = unsafe {
            F2AggLeafArgs::ws(1, 0)
                .ps([(&raw mut st.mt).cast()])
                .qa(A_MEM_TRACKER)
        };
    }
    unsafe { sift_host_pg_mcxt_reset(st.rcx.cast(), ptr::null_mut()) };
    if !st.km.is_null() {
        let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 3, 7, &[st.km]) };
    }
    st.ts = ptr::null_mut();
    st.ts_slot = ptr::null_mut();
    st.row_cx = ptr::null_mut();
    st.vals = ptr::null_mut();
    st.kr_vals = ptr::null_mut();
    st.nulls = ptr::null_mut();
    st.kr_nulls = ptr::null_mut();
    st.cur_kr_vals = ptr::null_mut();
    st.cur_kr_nulls = ptr::null_mut();
    st.kr_mt = ptr::null_mut();
    st.pcubes = ptr::null_mut();
    st.pkey = ptr::null_mut();
    st.pmonth = ptr::null_mut();
    st.w_cur = ptr::null();
    st.fallback = ptr::null();
    st.member_key_datum = 0;
    st.mt_init = false;
    st.buf_cubes = false;
    st.started = false;
    st.from_summary = false;
    st.inexact = false;
    st.npending = 0;
    st.cap_pending = 0;
    st.nrows = 0;
    st.cap_rows = 0;
    st.at = 0;
    st.mode = 0;
    st.keys_read = 0;
    st.merged_keys = 0;
    st.heap_fetches = 0;
    st.nkeys = -1;
    st.dset1_meas = -1;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_end(node: *mut c_void) {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    unsafe { scope_reset(st) };
    let nch = unsafe { pg_list_len(m.p[1]) };
    for i in 0..nch {
        let e = unsafe {
            F2AggLeafArgs::ws(2, 3)
                .ps([unsafe { pg_list_nth(m.p[1], i) }])
                .qc(201)
        };
    }
    unsafe { sift_host_pg_mcxt_delete(st.rcx.cast(), ptr::null_mut()) };
    if !st.rel.is_null() {
        let cl = unsafe { F2AggLeafArgs::ws(8, 0).ps([st.rel]).qa(A_REL_OPEN_CLOSE) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_rescan(node: *mut c_void) {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    unsafe { scope_reset(st) };
    let rs = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 9, 7, &[node]) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_explain(
    node: *mut c_void,
    ancestors: *mut c_void,
    es: *mut c_void,
) {
    let m = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &*m.p[0].cast::<CScopeStateTail>() };
    let sp = unsafe { &*st.spec };
    let mut layout = CSiftScopeInputLayout::default();
    let ly = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([3, -1, m.s[1]])
            .ps([st.spec.cast(), (&raw mut layout).cast()])
            .qc(201)
    };
    let show = CScopeShow {
        rel: st.rel,
        spec: st.spec.cast(),
        key: if layout.expr_key >= 0 {
            unsafe { pg_list_nth(m.p[2], layout.expr_key) }
        } else {
            ptr::null()
        },
        nkeys: if st.started { st.nkeys } else { -1 },
        fallback: st.fallback,
    };
    let mut rn = F2AggLeafArgs::ws(4, 0);
    rn.w[1] = if sp.summary_oid != 0 {
        sp.summary_oid
    } else {
        sp.relid
    };
    unsafe { call_a(A_REL_META, &mut rn, ptr::null_mut()) };
    let mut et = F2AggLeafArgs::ws(10, 0).ps([es]);
    et.p[1] = if sp.is_table && sp.summary_oid == 0 {
        c"Table".as_ptr().cast_mut().cast()
    } else {
        c"Index".as_ptr().cast_mut().cast()
    };
    et.p[2] = rn.p[0];
    unsafe { call_c(200, &mut et, ptr::null_mut()) };
    let nsc = unsafe { pg_list_len(st.scopes) };
    if nsc != 1 {
        let ei = unsafe {
            F2AggLeafArgs::ws(10, 2)
                .is_arr([i64::from(nsc)])
                .ps([es, c"Partitions Considered".as_ptr().cast_mut().cast()])
                .qc(200)
        };
    }
    if !st.rel.is_null() {
        let sh = unsafe {
            F2AggLeafArgs::ws(3, 10)
                .ps([(&raw const show).cast_mut().cast(), m.p[6], ancestors, es])
                .qc(201)
        };
    }
    let src_s = if !st.started {
        c"Summary or join"
    } else if st.from_summary {
        if sp.topk {
            c"Stored Top-N"
        } else {
            c"Stored summary"
        }
    } else {
        c"Join"
    };
    et.p[1] = c"Scope Source".as_ptr().cast_mut().cast();
    et.p[2] = src_s.as_ptr().cast_mut().cast();
    unsafe { call_c(200, &mut et, ptr::null_mut()) };
    if st.started && st.from_summary && !sp.topk {
        et.p[1] = c"Summary Coverage".as_ptr().cast_mut().cast();
        et.p[2] = if st.mode == SIFT_SERVE_DELTA_CUBE {
            c"Corrected with changes".as_ptr().cast_mut().cast()
        } else {
            c"Current".as_ptr().cast_mut().cast()
        };
        unsafe { call_c(200, &mut et, ptr::null_mut()) };
        let eu = unsafe {
            F2AggLeafArgs::ws(10, 3)
                .us_arr([st.keys_read])
                .ps([es, c"Stored Summaries Read".as_ptr().cast_mut().cast()])
                .qc(200)
        };
    }
    if st.started && st.from_summary && sp.fetch_index != 0 {
        let eu = unsafe {
            F2AggLeafArgs::ws(10, 3)
                .us_arr([st.heap_fetches])
                .ps([es, c"Heap Fetches".as_ptr().cast_mut().cast()])
                .qc(200)
        };
    }
    let an = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 10, 4, &[es]) };
    if an.b[0] && st.started {
        let xe = unsafe {
            F2AggLeafArgs::ws(3, 9)
                .ps([m.u[0] as usize as *mut c_void, es])
                .qc(201)
        };
    }
}
