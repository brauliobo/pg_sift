//! Rust leaf wrappers & migrated orchestration for `r3_f2su_ffi::unnest_two_*` (replacing `f2_agg_pg_unnest_two.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_DATUM_OP, A_EXPR_PRED, A_REL_META, A_STR_NODE, A_TYPE_OP, F2AggLeafArgs, call_a, call_c,
    pg_list_len, pg_list_nth_int,
};
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_f2su_ffi::unnest_run::abi::{CSiftAggCol, CSiftAggScanSrc, CSiftAggState};

pub(crate) unsafe fn t_pg_date_in_range(base: *const c_void, lo: i64, hi: i64) -> bool {
    let a = unsafe {
        F2AggLeafArgs::ws(4, 0)
            .ps([base.cast_mut()])
            .is_arr([lo, hi])
            .qa(A_EXPR_PRED)
    };
    a.b[0]
}

pub(crate) unsafe fn t_pg_node_pred(a0: *const c_void, b0: *const c_void, kind: c_int) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3, a0 as usize as u32])
            .ss_arr([kind])
            .ps([a0.cast_mut(), b0.cast_mut()])
            .qa(A_EXPR_PRED)
    };
    a.b[0]
}

pub(crate) unsafe fn t_pg_same_scan_exprs(a0: *mut c_void, b0: *mut c_void) -> bool {
    let x = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 0, 0, &[a0]) };
    let y = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 0, 0, &[b0]) };
    if !x.b[0] || !y.b[0] {
        return false;
    }
    unsafe { t_pg_node_pred(x.p[0], y.p[0], 0) }
}

unsafe fn t_same_lexpr(a: *mut c_void, b: *mut c_void) -> bool {
    unsafe {
        t_pg_node_pred(a, ptr::null(), 1)
            && (t_pg_node_pred(a, b, 0)
                || (t_pg_node_pred(a, ptr::null(), 4)
                    && t_pg_node_pred(b, ptr::null(), 4)
                    && t_pg_same_scan_exprs(a, b)))
    }
}

unsafe fn t_same_lookup(ast: *const CSiftAggState, a_id: c_int, b_id: c_int) -> bool {
    let la =
        unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 1, a_id, &[ast.cast_mut().cast()]) };
    let ra =
        unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 1, b_id, &[ast.cast_mut().cast()]) };
    if !la.b[0]
        || !ra.b[0]
        || la.w[0] != ra.w[0]
        || !la.b[1]
        || !ra.b[1]
        || la.w[1] == 0
        || la.w[1] != ra.w[1]
    {
        return false;
    }
    if !unsafe { t_same_lexpr(la.p[0], ra.p[0]) && t_same_lexpr(la.p[1], ra.p[1]) } {
        return false;
    }
    if la.w[2] != 0 || ra.w[2] != 0 {
        // IndexScan or IndexOnlyScan
        if la.w[2] != ra.w[2] || la.w[3] != ra.w[3] {
            return false;
        }
        if !unsafe {
            t_same_lexpr(la.p[2], ra.p[2])
                && t_same_lexpr(la.p[3], ra.p[3])
                && t_same_lexpr(la.p[4], ra.p[4])
        } {
            return false;
        }
        if !la.p[5].is_null() || !ra.p[5].is_null() {
            return unsafe { t_pg_node_pred(la.p[5], ra.p[5], 0) };
        }
    }
    true
}

pub(crate) unsafe fn t_pg_same_expr(
    ast: *const CSiftAggState,
    a0: *mut c_void,
    b0: *mut c_void,
) -> bool {
    let x = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 0, 1, &[a0]) };
    let y = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 0, 1, &[b0]) };
    if x.b[1] || y.b[1] || !unsafe { t_pg_node_pred(x.p[0], y.p[0], 0) } {
        return false;
    }
    let nx = unsafe { pg_list_len(x.p[1]) };
    let ny = unsafe { pg_list_len(y.p[1]) };
    if nx != ny {
        return false;
    }
    for i in 0..nx {
        let pa = unsafe { pg_list_nth_int(x.p[1], i) };
        let pb = unsafe { pg_list_nth_int(y.p[1], i) };
        if !unsafe { t_same_lookup(ast, pa, pb) } {
            return false;
        }
    }
    true
}

pub(crate) unsafe fn t_pg_same_resid(
    ast: *const CSiftAggState,
    bx: *const CSiftAggExt,
    l: *mut c_void,
    r: *mut c_void,
    sc_cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool,
    arg: *mut c_void,
) -> bool {
    let ax = unsafe { (*(*ast).spec).ext };
    let m = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qc(
            204,
            0,
            2,
            &[
                l,
                ax.cast(),
                bx.cast_mut().cast(),
                sc_cb as usize as *mut c_void,
                arg,
            ],
        )
    };
    if !m.b[0] {
        return false;
    }
    let cr = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qc(
            204,
            0,
            3,
            &[r, ptr::null_mut(), bx.cast_mut().cast()],
        )
    };
    if !unsafe { t_pg_node_pred(m.p[0], ptr::null(), 6) || t_pg_node_pred(cr.p[0], ptr::null(), 6) }
    {
        return unsafe { t_pg_node_pred(m.p[0], cr.p[0], 0) };
    }
    unsafe {
        t_pg_node_pred(m.p[0], ptr::null(), 5)
            && t_pg_node_pred(cr.p[0], ptr::null(), 5)
            && t_pg_same_expr(ast, m.p[0], cr.p[0])
    }
}

pub(crate) unsafe fn t_pg_arm_unwrap(
    node: *mut c_void,
    ast_out: *mut *mut CSiftAggState,
    sub_tl_out: *mut *mut c_void,
    node_tl_out: *mut *mut c_void,
    is_unnest_out: *mut bool,
) -> bool {
    unsafe { *sub_tl_out = ptr::null_mut() };
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 2, 0, &[node]) };
    if !a.b[0] {
        return false;
    }
    unsafe {
        *ast_out = a.p[0].cast();
        *sub_tl_out = a.p[1];
        *node_tl_out = a.p[2];
        *is_unnest_out = a.b[1];
    }
    true
}

pub(crate) unsafe fn t_pg_tle_expr(tl: *const c_void, att: c_int) -> *const c_void {
    let a = unsafe {
        F2AggLeafArgs::ws(5, att)
            .bs_arr([true])
            .ps([tl.cast_mut()])
            .qa(A_EXPR_PRED)
    };
    a.p[0]
}

pub(crate) unsafe fn t_pg_unique_id(
    src: *const CSiftAggScanSrc,
    attno: c_int,
    typid: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sr = unsafe { &*src };
    let att = if !sr.index.is_null() {
        let mut ik = F2AggLeafArgs::ws(3, attno).ps([sr.index]);
        unsafe { call_a(A_REL_META, &mut ik, err) };
        ik.s[1]
    } else {
        attno
    };
    if att <= 0 {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let (st, rm) = unsafe {
        F2AggLeafArgs::default()
            .ps([sr.heap])
            .run_a(A_REL_META, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let (st, tc) = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([5, typid])
            .run_a(A_TYPE_OP, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let (st, uq) = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([4, rm.w[0], tc.w[0]])
            .ss_arr([0, att])
            .run_c(204, err)
    };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = uq.b[0] };
    }
    st
}

pub(crate) unsafe fn t_pg_node_natts(ps: *mut c_void, td_out: *mut *mut c_void) -> c_int {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 6, &[ps]) };
    if !td_out.is_null() {
        unsafe { *td_out = a.p[0] };
    }
    a.s[1]
}

pub(crate) unsafe fn t_pg_ast_meta(
    ast: *const CSiftAggState,
    qcx_out: *mut *mut c_void,
    started_out: *mut bool,
    in_keys_max_out: *mut c_int,
) -> *mut c_void {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(204, 3, 0, &[ast.cast_mut().cast()]) };
    unsafe {
        if !qcx_out.is_null() {
            *qcx_out = a.p[1];
        }
        if !started_out.is_null() {
            *started_out = a.b[0];
        }
        if !in_keys_max_out.is_null() && (*ast).nsources > 0 {
            *in_keys_max_out = a.s[0];
        }
    }
    a.p[0]
}

pub(crate) unsafe fn t_pg_detoast_str(
    d: usize,
    ptr_out: *mut *const c_char,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(3, 0).us_arr([d as u64]);
    let st = unsafe { call_a(A_DATUM_OP, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ptr_out = a.p[0].cast();
            *len_out = a.w[0];
        }
    }
    st
}

pub(crate) unsafe fn t_pg_fold_direct_inputs(
    inputs: *mut c_void,
    nout: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([1, nout])
        .ps([inputs]);
    let st = unsafe { call_c(204, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}

pub(crate) unsafe fn t_pg_fold_new(
    spec: *const CSiftAggSpec,
    inputs: *mut c_void,
    fcx: *mut c_void,
    pcx: *mut c_void,
    desc: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(4, 2).ps([spec.cast_mut().cast(), inputs, fcx, pcx, desc]);
    let st = unsafe { call_c(204, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}

pub(crate) unsafe fn t_pg_slot_ops(
    ad: *mut c_void,
    s: *mut c_void,
    op: c_int,
    mk_out: *mut *mut c_void,
    vals_out: *mut *mut usize,
    nulls_out: *mut *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 3 {
        let mut mk = F2AggLeafArgs::ws(9, 15).ps([ad]);
        let st = unsafe { call_c(200, &mut mk, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut an = F2AggLeafArgs::ws(9, 24).ps([mk.p[0]]);
        let st = unsafe { call_c(200, &mut an, err) };
        if st == SiftStatus::Ok {
            unsafe { *mk_out = an.p[0] };
        }
        return st;
    }
    let mut a = F2AggLeafArgs::ws(9, 0);
    match op {
        0 => {
            a.s[0] = 22;
            a.p[0] = s;
            unsafe { call_c(200, &mut a, ptr::null_mut()) };
        }
        1 => {
            a.s[0] = 23;
            a.p[0] = s;
            unsafe { call_c(200, &mut a, ptr::null_mut()) };
        }
        2 if !s.is_null() => {
            a.s[0] = 16;
            a.p[0] = s;
            unsafe { call_c(200, &mut a, ptr::null_mut()) };
        }
        _ => {}
    }
    if !vals_out.is_null() || !nulls_out.is_null() {
        let sl = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 21, &[s]) };
        unsafe {
            if !vals_out.is_null() {
                *vals_out = sl.p[0].cast();
            }
            if !nulls_out.is_null() {
                *nulls_out = sl.p[1].cast();
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn t_pg_spine_rescan(spine: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(2, 2).ps([spine]);
    unsafe { call_c(201, &mut a, err) }
}

pub(crate) unsafe fn t_pg_genkeys_new(
    cx: *mut c_void,
    spec: *const CSiftAggSpec,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(4, 3).ps([cx, spec.cast_mut().cast()]);
    let st = unsafe { call_c(204, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}

pub(crate) unsafe fn t_pg_genkeys_intern(
    codes: *mut c_void,
    k: c_int,
    d: usize,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([4, k])
        .us_arr([d as u64])
        .ps([codes]);
    let st = unsafe { call_c(204, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.i[0] };
    }
    st
}

pub(crate) unsafe fn t_pg_genkeys_slice_apply(
    codes: *mut c_void,
    rem: u64,
    bs: *const CSiftBatchSel,
    keys: *const *mut CSiftVec,
    keys_out: *mut *const *mut CSiftVec,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it_buf = [0u64; 32];
    let mut bd_buf = [0u64; 600];
    let mut a = F2AggLeafArgs::ws(4, 5).us_arr([rem]).ps([
        codes,
        bs.cast_mut().cast(),
        keys.cast_mut().cast(),
        it_buf.as_mut_ptr().cast(),
        bd_buf.as_mut_ptr().cast(),
    ]);
    let st = unsafe { call_c(204, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ok_out = a.b[0];
            if a.b[0] {
                *keys_out = a.p[0].cast();
            }
        }
    }
    st
}

pub(crate) unsafe fn t_pg_star_open_route(
    ast: *mut CSiftAggState,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(4, 6).ps([ast.cast()]);
    let st = unsafe { call_c(204, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}

pub(crate) unsafe fn t_pg_explain(arms: i32, batches: u64, es: *mut c_void) {
    if arms > 0 {
        let _a = unsafe {
            F2AggLeafArgs::ws(10, 2)
                .is_arr([i64::from(arms)])
                .ps([es, c"Streamed Arms".as_ptr().cast_mut().cast()])
                .qc(200)
        };
    }
    if batches > 0 {
        let _a = unsafe {
            F2AggLeafArgs::ws(10, 3)
                .us_arr([batches])
                .ps([es, c"Parallel Stream Batches".as_ptr().cast_mut().cast()])
                .qc(200)
        };
    }
}
