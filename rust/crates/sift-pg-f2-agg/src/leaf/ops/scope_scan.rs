use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::common::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use sift_pg_agg_plan::plan::scope::plan_path::CSiftScopeInputLayout;
use sift_pg_f2_scope::scope::common::Datum;
use sift_pg_f2_scope::scope::exec::run::abi::{CScopeStateTail, SCOPE_COL_KEY, SCOPE_COL_MONTH};
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_LIST_OP, A_MCXT_CREATE, A_MEM_TRACKER, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE,
    A_TYPE_OP, F2AggLeafArgs, call_a, call_c, pg_bms_is_member, pg_list_len, pg_list_nth,
    pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch,
};

use crate::consts::SIFT_SERVE_DELTA_CUBE;

#[repr(C)]
struct CScopeShow {
    rel: *mut sift_abi::HostRel,
    spec: *const c_void,
    key: *const c_void,
    nkeys: i64,
    fallback: *const c_char,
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
        let ie = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 2, 4, &[e, ps]) };
        let et = unsafe { F2AggLeafArgs::ws(3, 0).ptrs((e,)).qa(A_NODE_UNPACK) };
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
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[node]) };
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
            .ptrs((cs, ps))
            .qc(201)
    };
    let kept = kp.p[0];
    let packed_list = unsafe { pg_list_nth(cpriv, 0) };
    let np = unsafe { pg_list_len(packed_list) };
    for idx in 0..np {
        if unsafe { pg_bms_is_member(idx, kept) } {
            let up = unsafe {
                sift_pg_f2_storage::storage::leaf_bridge::qc(
                    201,
                    3,
                    1,
                    &[pg_list_nth(packed_list, idx)],
                )
            };
            let ap = unsafe {
                F2AggLeafArgs::ws(5, 0)
                    .ptrs((st.scopes, up.p[0]))
                    .qa(A_LIST_OP)
            };
            st.scopes = ap.p[0];
        }
    }
    st.spec = if !st.scopes.is_null() {
        unsafe { pg_list_nth(st.scopes, 0) }.cast()
    } else {
        let up = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::qc(201, 3, 1, &[pg_list_nth(packed_list, 0)])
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
            let gr = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 3, 2, &[expr]) };
            st.time_grain = gr.w[0];
        }
    }
    if !st.scopes.is_null() {
        let mut ro = F2AggLeafArgs::default().ws_arr([if sp.is_table { 0 } else { 1 }, sp.relid]);
        ro.s[0] = 1; // AccessShareLock
        unsafe { call_a(A_REL_OPEN_CLOSE, &mut ro, ptr::null_mut()) };
        st.rel = ro.p[0].cast();
    }
    // `estate->es_query_cxt` via op 108 w=2 s=22
    let mut ei = F2AggLeafArgs::ws(2, 22).ptrs((estate,));
    unsafe { sift_pg_f2_storage::storage::leaf_bridge::call_b(108, &mut ei, ptr::null_mut()) };
    let mc = unsafe {
        F2AggLeafArgs::default()
            .ptrs((ei.p[0], c"sift agg scope rows".as_ptr().cast_mut()))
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
                    .ptrs((st.rel,))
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
                .ptrs((pg_list_nth(cplans, idx), estate))
                .qc(201)
        };
        let ap = unsafe { F2AggLeafArgs::ws(5, 0).ptrs((cps, ci.p[0])).qa(A_LIST_OP) };
        cps = ap.p[0];
    }
    let _scps = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 3, 17, &[node, cps]) };

    let mut layout = CSiftScopeInputLayout::default();
    let _ly = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([3, ncp, pg_list_len(exprs)])
            .ptrs((st.spec, &raw mut layout))
            .qc(201)
    };

    if layout.expr_key >= 0 {
        let ke = unsafe { pg_list_nth(exprs, layout.expr_key) };
        let ie = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 2, 4, &[ke, ps]) };
        st.key = ie.p[0];
        let et = unsafe { F2AggLeafArgs::ws(3, 0).ptrs((ke,)).qa(A_NODE_UNPACK) };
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
            sift_pg_f2_storage::storage::leaf_bridge::pg_init_expr_at(exprs, layout.expr_limit, ps)
        };
    }
    if layout.expr_offset >= 0 {
        st.offset = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::pg_init_expr_at(exprs, layout.expr_offset, ps)
        };
    }
    if layout.expr_member_cover >= 0 {
        let e = unsafe { pg_list_nth(exprs, layout.expr_member_cover) };
        st.member_cover =
            unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 2, 4, &[e, ps]).p[0] };
        let et = unsafe { F2AggLeafArgs::ws(3, 0).ptrs((e,)).qa(A_NODE_UNPACK) };
        st.member_cover_type = et.w[0];
    }
    if sp.topk {
        let su = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::qc(
                201,
                3,
                4,
                &[pg_list_nth(cpriv, 1), estate],
            )
        };
        st.scan_spec = su.p[0].cast();
    }
}

unsafe extern "C" fn scope_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[ss]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    let slot = m.p[8];
    let _cl = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(200, 9, 22, &[slot]) };
    if !st.ts.is_null() {
        let gt = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::qc(201, 2, 18, &[st.ts, st.ts_slot])
        };
        if !gt.b[0] {
            return ptr::null_mut();
        }
        let cp = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::qc(200, 9, 17, &[slot, st.ts_slot])
        };
        return cp.p[0];
    }
    if st.at >= st.nrows {
        return ptr::null_mut();
    }
    let sl = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 2, 21, &[slot]) };
    let ncols = unsafe { (*st.spec).ncols } as usize;
    unsafe {
        ptr::copy_nonoverlapping(*st.vals.add(st.at as usize), sl.p[0].cast::<Datum>(), ncols);
        ptr::copy_nonoverlapping(*st.nulls.add(st.at as usize), sl.p[1].cast::<bool>(), ncols);
    }
    st.at += 1;
    let sv = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(200, 9, 23, &[slot]) };
    sv.p[0]
}

unsafe fn join_next(plans: *mut c_void, slot: *mut c_void) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, err| {
            let mut next = F2AggLeafArgs::ws(2, 1).ptrs((pg_list_nth(plans, 0),));
            let status = call_c(201, &mut next, err);
            if status != sift_abi::SiftStatus::Ok || next.b[0] {
                return status;
            }
            let mut copy = F2AggLeafArgs::ws(9, 17).ptrs((slot, next.p[0]));
            *out = slot;
            call_c(200, &mut copy, err)
        })
    }
}

unsafe extern "C" fn join_next_cb(ss: *mut c_void) -> *mut c_void {
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[ss]) };
    unsafe { join_next(m.p[1], m.p[8]) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_exec(node: *mut c_void) -> *mut c_void {
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    let old = unsafe { pg_mcxt_current() };
    if !st.started {
        let estate = if m.b[0] {
            m.u[0] as usize as *mut c_void
        } else {
            ptr::null_mut()
        };
        let mut start = F2AggLeafArgs::ws(3, 8).ptrs((node, estate));
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(st.rel.cast(), |err| call_c(201, &mut start, err))
        };
    }
    let slot = if !st.from_summary && unsafe { (*st.spec).fallback_final } {
        unsafe { join_next(m.p[1], m.p[9]) }
    } else {
        let mut es = F2AggLeafArgs::ws(2, 20).ptrs((node,));
        es.p[1] = if st.from_summary {
            scope_next_cb as *const () as usize as *mut c_void
        } else {
            join_next_cb as *const () as usize as *mut c_void
        };
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |err| call_c(201, &mut es, err))
        };
        es.p[0]
    };
    unsafe { pg_mcxt_switch(old) };
    slot
}

unsafe fn scope_reset(st: &mut CScopeStateTail) {
    if !st.ts_slot.is_null() {
        let _a = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(200, 9, 16, &[st.ts_slot]) };
    }
    if !st.ts.is_null() {
        let _a = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 2, 19, &[st.ts]) };
    }
    if st.mt_init {
        let _a = unsafe {
            F2AggLeafArgs::ws(1, 0)
                .ptrs((&raw mut st.mt,))
                .qa(A_MEM_TRACKER)
        };
    }
    unsafe { sift_host_pg_mcxt_reset(st.rcx.cast(), ptr::null_mut()) };
    if !st.km.is_null() {
        let _a = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 3, 7, &[st.km]) };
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
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    unsafe { scope_reset(st) };
    let nch = unsafe { pg_list_len(m.p[1]) };
    for i in 0..nch {
        let _e = unsafe {
            F2AggLeafArgs::ws(2, 3)
                .ptrs((pg_list_nth(m.p[1], i),))
                .qc(201)
        };
    }
    unsafe { sift_host_pg_mcxt_delete(st.rcx.cast(), ptr::null_mut()) };
    if !st.rel.is_null() {
        let _cl = unsafe { F2AggLeafArgs::ws(8, 0).ptrs((st.rel,)).qa(A_REL_OPEN_CLOSE) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_rescan(node: *mut c_void) {
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &mut *m.p[0].cast::<CScopeStateTail>() };
    unsafe { scope_reset(st) };
    let _rs = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(200, 9, 7, &[node]) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_explain(
    node: *mut c_void,
    ancestors: *mut c_void,
    es: *mut c_void,
) {
    let m = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(201, 0, 0, &[node]) };
    let st = unsafe { &*m.p[0].cast::<CScopeStateTail>() };
    let sp = unsafe { &*st.spec };
    let mut layout = CSiftScopeInputLayout::default();
    let _ly = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([3, -1, m.s[1]])
            .ptrs((st.spec, &raw mut layout))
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
    let mut et = F2AggLeafArgs::ws(10, 0).ptrs((es,));
    et.p[1] = if sp.is_table && sp.summary_oid == 0 {
        c"Table".as_ptr().cast_mut().cast()
    } else {
        c"Index".as_ptr().cast_mut().cast()
    };
    et.p[2] = rn.p[0];
    unsafe { call_c(200, &mut et, ptr::null_mut()) };
    let nsc = unsafe { pg_list_len(st.scopes) };
    if nsc != 1 {
        let _ei = unsafe {
            F2AggLeafArgs::ws(10, 2)
                .is_arr([i64::from(nsc)])
                .ptrs((es, c"Partitions Considered".as_ptr().cast_mut()))
                .qc(200)
        };
    }
    if !st.rel.is_null() {
        let _sh = unsafe {
            F2AggLeafArgs::ws(3, 10)
                .ptrs(((&raw const show).cast_mut(), m.p[6], ancestors, es))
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
        let _eu = unsafe {
            F2AggLeafArgs::ws(10, 3)
                .us_arr([st.keys_read])
                .ptrs((es, c"Stored Summaries Read".as_ptr().cast_mut()))
                .qc(200)
        };
    }
    if st.started && st.from_summary && sp.fetch_index != 0 {
        let _eu = unsafe {
            F2AggLeafArgs::ws(10, 3)
                .us_arr([st.heap_fetches])
                .ptrs((es, c"Heap Fetches".as_ptr().cast_mut()))
                .qc(200)
        };
    }
    let an = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(200, 10, 4, &[es]) };
    if an.b[0] && st.started {
        let _xe = unsafe {
            F2AggLeafArgs::ws(3, 9)
                .ptrs((m.u[0] as usize as *mut c_void, es))
                .qc(201)
        };
    }
}
