//! Rust leaf wrappers & migrated orchestration for `f2_agg_pg_scope_ext.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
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

use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ARRAY_OP, A_DATUM_OP, A_EXPR_PRED, A_FUNC_TZ_OP, A_LIST_OP, A_MCXT_CREATE, A_MEM_TRACKER,
    A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE, A_STORE_META, A_STR_NODE, A_TYPE_OP,
    F2AggLeafArgs, call_a, call_b, call_c, pg_list_len, pg_list_nth, pg_list_nth_int,
    pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;
use crate::r3_f2su_ffi::Datum;
use crate::r3_f2su_ffi::scope_run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::agg::consts::SIFT_MEM_GEN_BLOCK;

pub(crate) unsafe fn f2s_pg_entity_op(
    sc: *mut c_void,
    op: i32,
    a0: i64,
    a1: u32,
    span: ScopeSpanC,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u_out: *mut u32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4, a1])
        .ss_arr([op])
        .is_arr([a0, span.lo, span.hi])
        .bs_arr([span.all, span.hi_open])
        .ps([sc, p0, p1, p2]);
    let mut blegs_buf = [0u64; 16];
    if op == 15 {
        a.p[3] = blegs_buf.as_mut_ptr().cast();
    }
    let st = unsafe { call_c(201, &mut a, err) };
    if st == SiftStatus::Ok {
        match op {
            1 | 2 | 3 | 8 | 10 | 14 | 15 => unsafe { *b_out = a.b[0] },
            4 | 16 => unsafe { *u_out = a.w[0] },
            6 => unsafe {
                *p0.cast::<*mut c_void>() = a.p[0];
                *u_out = a.w[0];
            },
            17 | 18 => unsafe { *p2.cast::<*mut c_void>() = a.p[0] },
            _ => {}
        }
        if op == 10 || op == 14 {
            unsafe { *u_out = a.w[0] };
        }
    }
    st
}

#[repr(C)]
struct F2sBtreeCtx {
    heap: *mut c_void,
    uix: *mut c_void,
    close_heap: bool,
    eq: u32,
    slot: *mut c_void,
    null_slot: *mut c_void,
    scan: *mut c_void,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_btree_op(
    ctx_io: *mut *mut c_void,
    op: i32,
    uix_oid: u32,
    f0: bool,
    snap: *mut c_void,
    d0: Datum,
    ec: *mut c_void,
    p0: *mut c_void,
    p1: *mut c_void,
    oid_out: *mut u32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };
    if op == 4 {
        if !bc.is_null() {
            let r = unsafe { &*bc };
            let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 5, 18, &[r.scan]) };
            let mut ds = F2AggLeafArgs::ws(9, 16).ps([r.slot]);
            unsafe { call_c(200, &mut ds, ptr::null_mut()) };
            if !r.null_slot.is_null() {
                ds.p[0] = r.null_slot;
                unsafe { call_c(200, &mut ds, ptr::null_mut()) };
            }
            let mut cl = F2AggLeafArgs::ws(7, 0).ps([r.uix]);
            unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, ptr::null_mut()) };
            if r.close_heap {
                cl.w[0] = 6;
                cl.p[0] = r.heap;
                unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, ptr::null_mut()) };
            }
            unsafe { pg_pfree(bc.cast()) };
        }
        return SiftStatus::Ok;
    }
    if op == 0 {
        let (st, io) = unsafe {
            F2AggLeafArgs::default()
                .ws_arr([1, uix_oid])
                .ss_arr([1])
                .run_a(A_REL_OPEN_CLOSE, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let uix = io.p[0];
        let (st, eq) = unsafe { F2AggLeafArgs::ws(14, 0).ps([uix]).run_a(A_TYPE_OP, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            *ctx_io = ptr::null_mut();
            *oid_out = eq.w[0];
            *b_out = eq.w[1] != 0;
        }
        if eq.w[1] == 0 {
            let _cl = unsafe { F2AggLeafArgs::ws(7, 0).ps([uix]).qa(A_REL_OPEN_CLOSE) };
            return SiftStatus::Ok;
        }
        let m: *mut F2sBtreeCtx =
            unsafe { pg_mcxt_alloc(ptr::null_mut(), size_of::<F2sBtreeCtx>(), 0, true, err) }
                .cast();
        if m.is_null() {
            return SiftStatus::ErrOom;
        }
        let close_heap = !(!p0.is_null() && f0);
        let heap = if close_heap {
            let mut rm = F2AggLeafArgs::default().ps([if !p0.is_null() { p0 } else { uix }]);
            unsafe { call_a(A_REL_META, &mut rm, err) };
            let mut to = F2AggLeafArgs::default().ws_arr([0, rm.w[2]]).ss_arr([1]);
            let st = unsafe { call_a(A_REL_OPEN_CLOSE, &mut to, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            to.p[0]
        } else {
            p0
        };
        let mut sl = F2AggLeafArgs::ws(9, 14).ps([heap]);
        let st = unsafe { call_c(200, &mut sl, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut sc = F2AggLeafArgs::default()
            .ws_arr([5])
            .ss_arr([17, 1])
            .ps([heap, uix, snap]);
        let st = unsafe { call_c(201, &mut sc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let null_slot = if p0.is_null() {
            let mut ns = F2AggLeafArgs::ws(9, 14).ps([heap]);
            let _ = unsafe { call_c(200, &mut ns, err) };
            let mut an = F2AggLeafArgs::ws(9, 24).ps([ns.p[0]]);
            let _ = unsafe { call_c(200, &mut an, err) };
            ns.p[0]
        } else {
            ptr::null_mut()
        };
        unsafe {
            *m = F2sBtreeCtx {
                heap,
                uix,
                close_heap,
                eq: eq.w[1],
                slot: sl.p[0],
                null_slot,
                scan: sc.p[0],
            };
            *ctx_io = m.cast();
        }
        return SiftStatus::Ok;
    }
    if op == 1 {
        let r = unsafe { &*bc };
        let mut a = F2AggLeafArgs::default()
            .ws_arr([5, r.eq])
            .ss_arr([16])
            .us_arr([d0 as u64])
            .ps([r.scan, r.slot]);
        let st = unsafe { call_c(201, &mut a, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            *b_out = a.b[0];
            *p0.cast::<*mut c_void>() = r.slot;
        }
        if a.b[0] {
            let mut ga = F2AggLeafArgs::ws(2, 8).ps([r.slot]);
            return unsafe { call_c(201, &mut ga, err) };
        }
        return SiftStatus::Ok;
    }
    if op == 2 {
        let r = unsafe { &*bc };
        // Save/restore `ec->ecxt_scantuple` (offset 8 of ExprContext: NodeTag:4,pad:4,ecxt_scantuple:8).
        let saved = unsafe { *ec.cast::<*mut c_void>().add(1) };
        let mut se = F2AggLeafArgs::ws(9, 21).ps([ec, if f0 { r.slot } else { r.null_slot }]);
        unsafe { call_c(200, &mut se, err) };
        let mut ev = F2AggLeafArgs::ws(2, 5).ps([p0, ec]);
        let st = unsafe { call_c(201, &mut ev, err) };
        se.p[1] = saved;
        unsafe { call_c(200, &mut se, ptr::null_mut()) };
        if st == SiftStatus::Ok {
            unsafe {
                *p1.cast::<Datum>() = ev.u[0] as usize;
                *b_out = ev.b[0];
            }
        }
        return st;
    }
    // op == 3
    let att = p1 as isize as i32;
    let mut ga = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([7, att])
        .ps([p0]);
    let st = unsafe { call_c(201, &mut ga, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if ga.b[0] {
        unsafe { *b_out = false };
        return SiftStatus::Ok;
    }
    let mut at = F2AggLeafArgs::ws(9, att).ps([ga.p[1]]);
    unsafe { call_a(A_REL_META, &mut at, err) };
    let mut eq = F2AggLeafArgs::ws(1, 0)
        .us_arr([ga.u[0], d0 as u64])
        .bs_arr([at.b[0]])
        .ss_arr([at.s[1]]);
    let st = unsafe { call_a(A_DATUM_OP, &mut eq, err) };
    if st == SiftStatus::Ok {
        unsafe { *b_out = eq.b[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_two_op(
    op: i32,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    i0: i32,
    i1: i32,
    k0: i64,
    p_out: *mut *mut c_void,
    i_out: *mut i64,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    let set_p = |v: *mut c_void| {
        if !p_out.is_null() {
            unsafe { *p_out = v };
        }
    };
    let set_i = |v: i64| {
        if !i_out.is_null() {
            unsafe { *i_out = v };
        }
    };
    let set_b = |v: bool| {
        if !b_out.is_null() {
            unsafe { *b_out = v };
        }
    };
    match op {
        0 => {
            a.w[0] = 3;
            a.p[0] = a0;
            let st = unsafe { call_a(A_STORE_META, &mut a, err) };
            if st == SiftStatus::Ok {
                set_p(a.p[0]);
            }
            st
        }
        1..=5 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([op - 1, i0, i1])
                .ps([a0, b0, c0, d0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                if op == 1 {
                    set_i(a.i[0]);
                } else {
                    set_b(a.b[0]);
                }
            }
            st
        }
        6 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3])
                .ss_arr([2, i0])
                .ps([a0]);
            let st = unsafe { call_b(104, &mut a, err) };
            if st == SiftStatus::Ok {
                set_p(a.p[0]);
            }
            st
        }
        7 | 8 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([op - 2, i0, i1])
                .is_arr([k0])
                .ps([a0, b0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok && op == 7 {
                set_b(a.b[0]);
            }
            st
        }
        9 => {
            let mut s = F2AggLeafArgs::ws(2, 0).ps([a0]);
            unsafe { call_a(A_NODE_UNPACK, &mut s, err) };
            set_p(s.p[0]);
            let mut u = F2AggLeafArgs::default().ps([s.p[0]]);
            unsafe { call_a(A_NODE_UNPACK, &mut u, err) };
            let is_c = u.s[0] == 2;
            set_b(is_c);
            if is_c {
                set_i(i64::from(u.w[0]));
                unsafe {
                    *b0.cast::<Datum>() = u.u[0] as usize;
                    *c0.cast::<bool>() = u.b[0];
                }
            }
            SiftStatus::Ok
        }
        10 => {
            a.w[0] = if i1 == 0 { 0 } else { 1 };
            a.w[1] = i0 as u32;
            let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                set_i(i64::from(a.w[0]));
            }
            st
        }
        11 => {
            let mut a9 = F2AggLeafArgs::ws(0, 9).ps([ptr::null_mut(), ptr::null_mut(), a0]);
            unsafe { call_b(106, &mut a9, err) };
            let mut cl_buf = vec![0u8; a9.u[0] as usize];
            let mut ba = F2AggLeafArgs::ws(1, 0).ps([
                unsafe { pg_list_nth(a9.p[1], i0 - 1) },
                a0,
                cl_buf.as_mut_ptr().cast(),
            ]);
            let st = unsafe { call_b(104, &mut ba, err) };
            if st != SiftStatus::Ok || !ba.b[0] {
                set_b(false);
                return st;
            }
            let mut pi = F2AggLeafArgs::default()
                .ws_arr([1])
                .ss_arr([2, 0, 0])
                .ps([cl_buf.as_mut_ptr().cast()]);
            unsafe { call_b(106, &mut pi, err) };
            let ok = pi.s[0] == 1 && pi.w[0] == 0 && pi.w[1] == 2;
            set_b(ok);
            if ok {
                set_p(pi.p[1]);
                set_i(i64::from(pi.w[3]));
            }
            SiftStatus::Ok
        }
        12 => {
            // Op 12: map indpred, filter where, parse quals, compile vqual!
            let ispec = unsafe { &*d0.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggSpec>() };
            let ext = unsafe { &*ispec.ext };
            let mut where_l = ext.r#where;
            let indpred = unsafe { *p_out.add(2) };
            if !indpred.is_null() {
                let mut mp = F2AggLeafArgs::ws(5, 11).ps([a0, b0, indpred]);
                let st = unsafe { call_c(201, &mut mp, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let pred = mp.p[0];
                let mut rest: *mut c_void = ptr::null_mut();
                let nw = unsafe { pg_list_len(where_l) };
                for idx in 0..nw {
                    let q = unsafe { pg_list_nth(where_l, idx) };
                    let mut imp = F2AggLeafArgs::default().bs_arr([true]).ps([q, pred]);
                    let st = unsafe { call_a(A_EXPR_PRED, &mut imp, err) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    if !imp.b[0] {
                        let mut ap = F2AggLeafArgs::ws(5, 0).ps([rest, q]);
                        let _ = unsafe { call_a(A_LIST_OP, &mut ap, err) };
                        rest = ap.p[0];
                    }
                }
                where_l = rest;
            }
            let mut sm = F2AggLeafArgs::default().ps([a0]).bs_arr([true]);
            let _ = unsafe { call_a(A_STORE_META, &mut sm, err) };
            let r = crate::r3_f2su_ffi::unnest_run::abi::CUnLeaves {
                schema: sm.p[1].cast(),
                first: sm.p[2].cast(),
                key_leaf: sm.p[4].cast(),
            };
            let mut qstate = 0u32;
            let mut npo = 0i32;
            let st = unsafe {
                crate::r3_f2su_ffi::unnest_where::sift_rs_unnest_parse_quals(
                    a0,
                    (&raw const r).cast(),
                    where_l,
                    (*p_out.add(3)).cast(),
                    i0,
                    p_out.cast(),
                    &mut npo,
                    &mut qstate,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            set_i(i64::from(npo));
            let mut ok = qstate == 0; // SIFT_UNNEST_QUALS_EXACT
            let vq = if ok && !ispec.vqual.is_null() {
                let mut offer: crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer =
                    unsafe { zeroed() };
                offer.rel = a0;
                offer.schema = sm.p[1].cast();
                unsafe {
                    crate::f2e_f2agg_ffi::preagg_core_ffi::pred_vqual::vqual_compile_inner(
                        d0.cast(),
                        &raw const offer,
                        err,
                    )
                }
            } else {
                ptr::null_mut()
            };
            unsafe { *p_out.add(1) = vq.cast() };
            ok = ok && (ispec.vqual.is_null() || !vq.is_null());
            set_b(ok);
            SiftStatus::Ok
        }
        13 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([7, i0, i1])
                .ps([a0, b0, c0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                set_b(a.b[0]);
            }
            st
        }
        14 => {
            let st = match i0 {
                0 => {
                    a = F2AggLeafArgs::ws(9, 15).ps([a0]);
                    unsafe { call_c(200, &mut a, err) }
                }
                1 => {
                    a = F2AggLeafArgs::ws(2, 14).bs_arr([true]);
                    unsafe { call_c(201, &mut a, err) }
                }
                2 => {
                    a = F2AggLeafArgs::ws(9, 16).ps([a0]);
                    unsafe { call_c(200, &mut a, err) }
                }
                3 => {
                    a = F2AggLeafArgs::ws(2, 15).ps([a0]);
                    unsafe { call_c(201, &mut a, err) }
                }
                _ => {
                    a = F2AggLeafArgs::ws(9, 20).ps([a0]);
                    unsafe { call_c(200, &mut a, err) }
                }
            };
            if st == SiftStatus::Ok {
                set_p(if i0 <= 1 { a.p[0] } else { ptr::null_mut() });
            }
            st
        }
        15 => {
            if i0 < 0 {
                a.w[0] = 9;
                a.s[0] = 22;
                a.p[0] = a0;
                unsafe { call_c(200, &mut a, err) };
                let mut sl = F2AggLeafArgs::ws(2, 21).ps([a0]);
                unsafe { call_c(201, &mut sl, err) };
                let n = sl.s[0] as usize;
                unsafe {
                    ptr::write_bytes(sl.p[1].cast::<bool>(), 1, n);
                    ptr::write_bytes(sl.p[0].cast::<Datum>(), 0, n);
                }
                SiftStatus::Ok
            } else if i1 != 0 {
                a.w[0] = 9;
                a.s[0] = 23;
                a.p[0] = a0;
                unsafe { call_c(200, &mut a, err) }
            } else {
                let mut sl = F2AggLeafArgs::ws(2, 21).ps([a0]);
                unsafe { call_c(201, &mut sl, err) };
                unsafe {
                    *sl.p[1].cast::<bool>().add(i0 as usize) = false;
                    *sl.p[0].cast::<Datum>().add(i0 as usize) = k0 as usize;
                }
                SiftStatus::Ok
            }
        }
        16 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([8, i0])
                .ps([a0, b0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                set_p(a.p[0]);
            }
            st
        }
        17 | 18 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([9, i0])
                .bs_arr([op == 18])
                .ps([a0, b0, c0, d0]);
            unsafe { call_c(201, &mut a, err) }
        }
        _ => {
            a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([10, i0])
                .ps([a0, b0, c0, d0]);
            unsafe { call_c(201, &mut a, err) }
        }
    }
}
