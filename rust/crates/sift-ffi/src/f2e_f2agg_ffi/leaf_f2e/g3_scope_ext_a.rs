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

const SIFT_BUDGET_WORK_MEM: i32 = 0;
const SIFT_MEM_GEN_BLOCK: usize = 65536;

pub(crate) unsafe fn f2s_pg_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { pg_mcxt_switch(cx.cast()) }.cast()
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_list_op(
    op: i32,
    l: *const c_void,
    idx: i32,
    j: i32,
    p_out: *mut *mut c_void,
    d_out: *mut Datum,
    b_out: *mut bool,
    a_out: *mut i32,
    b_int: *mut i32,
) -> i32 {
    match op {
        0 => unsafe { pg_list_len(l) },
        1 => {
            unsafe { *p_out = pg_list_nth(l, idx) };
            0
        }
        2 => {
            let a = unsafe {
                F2AggLeafArgs::default()
                    .ps([unsafe { pg_list_nth(l, idx) }])
                    .qa(A_NODE_UNPACK)
            };
            unsafe {
                *d_out = a.u[0] as usize;
                *b_out = a.b[0];
            }
            0
        }
        3 => {
            let a = unsafe {
                F2AggLeafArgs::default()
                    .ps([unsafe { pg_list_nth(l, idx) }])
                    .qa(A_STR_NODE)
            };
            unsafe {
                *p_out = a.p[0];
                CStr::from_ptr(a.p[0].cast::<c_char>()).to_bytes().len() as i32
            }
        }
        4 => {
            let pl = unsafe { pg_list_nth(l, idx) };
            let nu = unsafe { F2AggLeafArgs::default().ps([pl]).qa(A_NODE_UNPACK) };
            if nu.s[0] == 8 {
                // Normal pointer List of Integer nodes
                let i1 = unsafe {
                    F2AggLeafArgs::ws(1, 0)
                        .ps([unsafe { pg_list_nth(pl, 0) }])
                        .qa(A_STR_NODE)
                };
                let s1 = unsafe { pg_list_nth(pl, 1) };
                let mut s1_u = F2AggLeafArgs::ws(1, 0).ps([s1]);
                // Check if Integer (NodeTag? Or try intVal when non-null and not String/List).
                // Better: `f2s_pg_list_op` op 4 handles both IntList & List<Integer>; use pg_list_nth_int when IntList!
                let mut i2 = F2AggLeafArgs::ws(1, 0).ps([s1]);
                let st2 = unsafe { call_a(A_STR_NODE, &mut i2, ptr::null_mut()) };
                unsafe {
                    *a_out = i1.s[0];
                    *b_int = if st2 == SiftStatus::Ok { i2.s[0] } else { 0 };
                }
            } else {
                unsafe {
                    *a_out = pg_list_nth_int(pl, 0);
                    *b_int = pg_list_nth_int(pl, 1);
                }
            }
            0
        }
        5 => {
            let a = unsafe {
                crate::f2e_f2agg_ffi::leaf_bridge::qc(
                    201,
                    3,
                    12,
                    &[unsafe { pg_list_nth(l, idx) }, unsafe { pg_list_nth(l, j) }],
                )
            };
            unsafe { *b_out = a.b[0] };
            0
        }
        6 => {
            let te = unsafe { pg_list_nth(l, idx) };
            let expr = unsafe { *te.cast::<*mut c_void>().add(1) };
            let a = unsafe { F2AggLeafArgs::default().ps([expr]).qa(A_NODE_UNPACK) };
            a.s[2]
        }
        _ => 0,
    }
}

pub(crate) unsafe fn f2s_pg_css_meta(
    css: *mut c_void,
    nps: *mut i32,
    nexprs: *mut i32,
    ptrs: *mut *const c_void,
) {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[css]) };
    unsafe {
        *nps = a.s[0];
        *nexprs = a.s[1];
        *ptrs = a.p[1];
        *ptrs.add(1) = a.p[2];
        *ptrs.add(2) = a.p[3];
        *ptrs.add(3) = a.p[4];
        *ptrs.add(4) = a.p[5];
        *ptrs.add(5) = a.p[6];
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_plan_op(
    op: i32,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    i0: i32,
    i1: i32,
    p_out: *mut *mut c_void,
    d_out: *mut Datum,
    b_out: *mut bool,
    oid_out: *mut u32,
    len_out: *mut i16,
    byval_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 | 1 => {
            // Switch to `ch->state->es_query_cxt`
            let estate = unsafe { *a0.cast::<*mut c_void>().add(2) };
            let mut ei = F2AggLeafArgs::ws(2, 22).ps([estate]);
            unsafe { call_b(108, &mut ei, err) };
            let old = unsafe { pg_mcxt_switch(ei.p[0].cast()) };
            a.w[0] = 2;
            a.s[0] = if op == 0 { 1 } else { 2 };
            a.p[0] = a0;
            let st = unsafe { call_c(201, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            if st == SiftStatus::Ok && op == 0 {
                unsafe { *p_out = if a.b[0] { ptr::null_mut() } else { a.p[0] } };
            }
            st
        }
        2 => {
            a = F2AggLeafArgs::ws(2, 6).ps([a0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let td = a.p[0];
            let natts = a.s[1];
            unsafe { *oid_out = natts as u32 };
            if !td.is_null() && !b0.is_null() && !c0.is_null() && natts >= i0 + i1 {
                for k in 0..i1 {
                    let mut at = F2AggLeafArgs::ws(9, i0 + k + 1).ps([td]);
                    unsafe { call_a(A_REL_META, &mut at, err) };
                    unsafe {
                        *b0.cast::<i16>().add(k as usize) = at.s[1] as i16;
                        *c0.cast::<bool>().add(k as usize) = at.b[0];
                    }
                }
            }
            SiftStatus::Ok
        }
        3 => {
            a = F2AggLeafArgs::default()
                .ws_arr([2])
                .ss_arr([7, i0])
                .ps([a0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe {
                *d_out = a.u[0] as usize;
                *b_out = a.b[0];
            }
            let mut at = F2AggLeafArgs::ws(9, i0).ps([a.p[1]]);
            unsafe { call_a(A_REL_META, &mut at, err) };
            unsafe {
                if !oid_out.is_null() {
                    *oid_out = at.w[0];
                }
                if !len_out.is_null() {
                    *len_out = at.s[1] as i16;
                }
                if !byval_out.is_null() {
                    *byval_out = at.b[0];
                }
            }
            SiftStatus::Ok
        }
        4 => {
            a = F2AggLeafArgs::ws(2, 5).ps([a0, b0, c0]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *d_out = a.u[0] as usize;
                    *b_out = a.b[0];
                }
            }
            st
        }
        5 => {
            if !oid_out.is_null() {
                let mut et = F2AggLeafArgs::ws(3, 0).ps([b0]);
                let st = unsafe { call_a(A_NODE_UNPACK, &mut et, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe { *oid_out = et.w[0] };
            }
            a.w[0] = 2;
            a.s[0] = 4;
            a.p[0] = b0;
            a.p[1] = a0;
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *p_out = a.p[0] };
            }
            st
        }
        6 => {
            a.u[0] = a0 as usize as u64;
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *oid_out = a.w[0];
                    *b0.cast::<*mut c_void>() = a.p[0];
                    *c0.cast::<*mut c_void>() = a.p[1];
                    *d_out = a.s[0] as usize;
                }
            }
            st
        }
        7 => {
            a.w[0] = 5;
            a.w[1] = i0 as u32;
            let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe {
                *b_out = a.b[0];
                *a0.cast::<*mut c_void>() = a.p[0];
                *b0.cast::<*mut c_void>() = a.p[1];
            }
            if !len_out.is_null() && !byval_out.is_null() {
                let mut ti = F2AggLeafArgs::default().ws_arr([3, i0 as u32]);
                let st = unsafe { call_a(A_TYPE_OP, &mut ti, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe {
                    *len_out = ti.s[0] as i16;
                    *byval_out = ti.b[0];
                }
            }
            SiftStatus::Ok
        }
        8 => {
            a = F2AggLeafArgs::default()
                .ws_arr([0, i0 as u32])
                .ps([a0])
                .us_arr([b0 as usize as u64]);
            let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *oid_out = a.w[0] };
            }
            st
        }
        9 => {
            a = F2AggLeafArgs::default()
                .ws_arr([1, i0 as u32])
                .ps([a0])
                .us_arr([b0 as usize as u64, c0 as usize as u64]);
            let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *b_out = a.b[0] };
            }
            st
        }
        10 => {
            a = F2AggLeafArgs::default()
                .us_arr([a0 as usize as u64])
                .ss_arr([i0])
                .bs_arr([i1 != 0]);
            let st = unsafe { call_a(A_DATUM_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    if !b0.is_null() {
                        *b0.cast::<usize>() = a.u[1] as usize;
                    }
                    *d_out = a.u[0] as usize;
                }
            }
            st
        }
        11 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3, i0 as u32, unsafe { *oid_out }])
                .ss_arr([i1])
                .ps([a0]);
            let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *b_out = a.b[0];
                    if !a.b[0] {
                        *p_out = a.p[0];
                        *d_out = a.u[0] as usize;
                    }
                }
            }
            st
        }
        12 => {
            if a0.is_null() || i0 < 1 {
                unsafe { *oid_out = 0 };
                return SiftStatus::Ok;
            }
            a.w[0] = 9;
            a.s[0] = i0;
            a.p[0] = a0;
            let st = unsafe { call_a(A_REL_META, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *oid_out = a.w[0] };
            }
            st
        }
        _ => {
            a = F2AggLeafArgs::ws(2, 0)
                .ps([a0])
                .us_arr([b0 as usize as u64, c0 as usize as u64]);
            let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *oid_out = a.s[0] as u32 };
            }
            st
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_rel_op(
    op: i32,
    oid: u32,
    f0: bool,
    f1: bool,
    rel: *mut c_void,
    km: *mut c_void,
    ord: i32,
    d: Datum,
    k: i64,
    p0: *mut *mut c_void,
    p1: *mut *mut c_void,
    p2: *mut *mut c_void,
    d_out: *mut Datum,
    k_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    match op {
        1 => {
            if !rel.is_null() {
                a.w[0] = if f0 { 8 } else { 7 };
                a.s[0] = i32::from(f1);
                a.p[0] = rel;
                unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, ptr::null_mut()) };
            }
            SiftStatus::Ok
        }
        2 => {
            a.p[0] = rel;
            unsafe { call_a(A_REL_META, &mut a, ptr::null_mut()) };
            unsafe {
                *k_out = i64::from((a.s[1] as u8) != b'i');
                *d_out = a.w[0] as usize;
            }
            SiftStatus::Ok
        }
        0 => {
            a.w[0] = if f1 {
                if f0 { 3 } else { 4 }
            } else if f0 {
                0
            } else {
                1
            };
            a.w[1] = oid;
            a.s[0] = 1;
            let st = unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *p0 = a.p[0] };
            }
            st
        }
        3 => {
            a.p[0] = rel;
            a.b[0] = f0;
            let st = unsafe { call_a(A_STORE_META, &mut a, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let sc = unsafe { &*a.p[1].cast::<crate::am_table_ffi::col_api::SiftColSchema>() };
            unsafe {
                *p0 = sc.cols.cast();
                *p1 = a.p[2];
            }
            if !p2.is_null() {
                if f0 {
                    unsafe { *p2 = ptr::null_mut() };
                } else {
                    let mut rm = F2AggLeafArgs::default().ps([rel]);
                    unsafe { call_a(A_REL_META, &mut rm, err) };
                    unsafe { *p2 = rm.p[3] };
                }
            }
            SiftStatus::Ok
        }
        4 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3, oid])
                .ss_arr([13])
                .ps([km])
                .us_arr([d as u64]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *k_out = a.i[0] };
            }
            st
        }
        5 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3, oid])
                .ss_arr([14])
                .ps([km])
                .is_arr([k]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *d_out = a.u[0] as usize };
            }
            st
        }
        6 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3, oid])
                .ss_arr([5, ord])
                .ps([rel]);
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *p0 = a.p[0] };
            }
            st
        }
        7 => {
            a.w[0] = 8;
            a.p[0] = rel;
            unsafe { call_a(A_REL_META, &mut a, err) }
        }
        _ => {
            let mut env = F2AggLeafArgs::ws(1, 0);
            unsafe { call_a(23, &mut env, err) };
            if !env.b[1] {
                unsafe { *k_out = 0 };
                return SiftStatus::Ok;
            }
            a.w[0] = 3;
            a.s[0] = 15;
            a.p[0] = unsafe { *p0 };
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *k_out = i64::from(a.b[0]) };
            }
            st
        }
    }
}

#[repr(C)]
struct F2sVarFind {
    ninputs: c_int,
    max_dim: c_int,
    inputs: [CSiftScopeDerivedInput; 32],
    bad: bool,
}

pub(crate) unsafe fn f2s_pg_derived_init(
    css: *mut c_void,
    de: *mut c_void,
    dd: *mut CSiftScopeDerivedDim,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut iv: F2sVarFind = unsafe { zeroed() };
    let mut w = F2AggLeafArgs::ws(3, 16).ps([de, (&raw mut iv).cast()]);
    let st = unsafe { call_c(201, &mut w, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let ok = !iv.bad && iv.ninputs > 0;
    unsafe { *ok_out = ok };
    if !ok {
        return SiftStatus::Ok;
    }
    let mut td = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([9, iv.max_dim + 1]);
    let st = unsafe { call_c(201, &mut td, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let desc = td.p[0];
    for a_idx in 0..=iv.max_dim {
        let mut e = F2AggLeafArgs::default()
            .ws_arr([2, INT4OID])
            .ss_arr([10, a_idx + 1, -1])
            .ps([desc]);
        let _ = unsafe { call_c(201, &mut e, err) };
    }
    for i in 0..iv.ninputs as usize {
        let inp = iv.inputs[i];
        let att = inp.dim + 1;
        let mut e = F2AggLeafArgs::default()
            .ws_arr([2, inp.in_type])
            .ss_arr([10, att, inp.in_typmod])
            .ps([desc]);
        let _ = unsafe { call_c(201, &mut e, err) };
        if inp.in_collid != 0 {
            let mut co = F2AggLeafArgs::default()
                .ws_arr([2, inp.in_collid])
                .ss_arr([11, att])
                .ps([desc]);
            let _ = unsafe { call_c(201, &mut co, err) };
        }
    }
    let _ = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::lc(201, 2, 12, &[desc], err) };
    let (st, sl) = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::lc(200, 9, 15, &[desc], err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut m = F2AggLeafArgs::default().ps([css]);
    unsafe { call_c(201, &mut m, err) };
    let ps = m.p[6];
    let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
    let mut ec = F2AggLeafArgs::ws(2, 14).ps([estate]);
    let st = unsafe { call_c(201, &mut ec, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut se = F2AggLeafArgs::ws(9, 21).ps([ec.p[0], sl.p[0]]);
    unsafe { call_c(200, &mut se, err) };
    let mut ie = F2AggLeafArgs::ws(2, 4).ps([de, ps]);
    let st = unsafe { call_c(201, &mut ie, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let in_bytes = (iv.ninputs as usize) * size_of::<CSiftScopeDerivedInput>();
    let in_buf = unsafe { pg_mcxt_alloc(ptr::null_mut(), in_bytes, 0, false, err) };
    if in_buf.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe {
        ptr::copy_nonoverlapping(iv.inputs.as_ptr(), in_buf.cast(), iv.ninputs as usize);
        *dd = CSiftScopeDerivedDim {
            state: ie.p[0],
            slot: sl.p[0],
            ectx: ec.p[0],
            ninputs: iv.ninputs,
            inputs: in_buf.cast(),
        };
    }
    SiftStatus::Ok
}

#[repr(C)]
struct CSiftF2MemberRow {
    id: i64,
    group: u32,
    weight: u32,
}

#[repr(C)]
struct CSiftF2MemberRead {
    mem: crate::r3_aex_ffi::group_abi::CSiftMemTracker,
    out: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    _pad0: u32,
    rows: *mut c_void,
    last: CSiftF2MemberRow,
    total: u32,
    limit: u32,
    map: *mut c_void,
    by_key: bool,
    _pad1: [u8; 7],
    key: i64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_live_key_members(
    base: *mut c_void,
    owner: *mut c_void,
    is_table: bool,
    ord: i32,
    snap: *mut c_void,
    km: *mut c_void,
    key: i64,
    out: *mut *mut i64,
    nout: *mut i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        *nout = 0;
        *ok_out = false;
    }
    let use_snap = if !snap.is_null() {
        snap
    } else {
        let mut sn = F2AggLeafArgs::ws(5, 12).bs_arr([true]);
        let st = unsafe { call_c(201, &mut sn, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        sn.p[0]
    };
    let mut ss = F2AggLeafArgs::default()
        .ws_arr([5])
        .ss_arr([13, ord])
        .ps([owner]);
    let mut st = unsafe { call_c(201, &mut ss, err) };
    let sspec = ss.p[0];
    if st == SiftStatus::Ok && !use_snap.is_null() && !sspec.is_null() {
        let heap = if is_table {
            base
        } else {
            let mut rm = F2AggLeafArgs::default().ps([base]);
            unsafe { call_a(A_REL_META, &mut rm, err) };
            let mut to = F2AggLeafArgs::default().ws_arr([0, rm.w[2]]).ss_arr([1]);
            st = unsafe { call_a(A_REL_OPEN_CLOSE, &mut to, err) };
            to.p[0]
        };
        if st == SiftStatus::Ok && !heap.is_null() {
            let old = unsafe { pg_mcxt_current() };
            let mut c1 = F2AggLeafArgs::ws(1, 0).ps([
                old.cast(),
                c"sift scope cover members".as_ptr().cast_mut().cast(),
            ]);
            st = unsafe { call_a(A_MCXT_CREATE, &mut c1, err) };
            let cx: *mut HostMemCtx = c1.p[0].cast();
            if st == SiftStatus::Ok {
                unsafe { pg_mcxt_switch(cx) };
                let mut c2 = F2AggLeafArgs::ws(1, 0)
                    .ps([cx.cast(), c"sift cover cursor".as_ptr().cast_mut().cast()]);
                st = unsafe { call_a(A_MCXT_CREATE, &mut c2, err) };
                let scx: *mut HostMemCtx = c2.p[0].cast();
                let mut mb =
                    F2AggLeafArgs::default()
                        .ws_arr([6])
                        .ss_arr([SIFT_BUDGET_WORK_MEM, 1, 1]);
                unsafe { call_a(A_MEM_TRACKER, &mut mb, err) };
                let share = ((mb.u[0] as usize) / 4).max(SIFT_MEM_GEN_BLOCK);
                let mut sm = [0u64; 16];
                let mut r: CSiftF2MemberRead = unsafe { zeroed() };
                r.out = sm.as_mut_ptr().cast();
                r.keys = &raw const key;
                r.nkeys = 1;
                let mut ms = F2AggLeafArgs::ws(7, 0)
                    .ps([
                        (&raw mut r.mem).cast(),
                        c"agg_scope_dedup".as_ptr().cast_mut().cast(),
                        cx.cast(),
                    ])
                    .us_arr([share as u64]);
                unsafe { call_a(A_MEM_TRACKER, &mut ms, err) };
                r.limit = (share / (size_of::<i64>() + size_of::<u32>()))
                    .min((i32::MAX - 1) as usize) as u32;
                let mut sb = F2AggLeafArgs::ws(5, 15).us_arr([(share / 16) as u64]);
                if st == SiftStatus::Ok {
                    st = unsafe { call_c(201, &mut sb, err) };
                    r.rows = sb.p[0];
                }
                if st == SiftStatus::Ok {
                    unsafe { pg_mcxt_switch(scx) };
                    let mut rm2 = F2AggLeafArgs::ws(5, 14).ps([
                        (&raw mut r).cast(),
                        heap,
                        owner,
                        sspec,
                        use_snap,
                        km,
                    ]);
                    st = unsafe { call_c(201, &mut rm2, err) };
                    unsafe {
                        pg_mcxt_switch(cx);
                        sift_host_pg_mcxt_delete(scx.cast(), ptr::null_mut());
                    }
                }
                if st == SiftStatus::Ok && r.total <= r.limit {
                    if r.last.weight > 0 {
                        let mut sw = F2AggLeafArgs::default()
                            .ws_arr([5])
                            .ss_arr([15, 1])
                            .ps([r.rows, (&raw mut r.last).cast()])
                            .us_arr([size_of::<CSiftF2MemberRow>() as u64]);
                        let _ = unsafe { call_c(201, &mut sw, err) };
                    }
                    unsafe {
                        pg_mcxt_switch(old);
                        *nout = r.total as i32;
                    }
                    if r.total > 0 {
                        let buf = unsafe {
                            pg_mcxt_alloc(
                                ptr::null_mut(),
                                (r.total as usize) * size_of::<i64>(),
                                0,
                                false,
                                err,
                            )
                        }
                        .cast::<i64>();
                        if !buf.is_null() {
                            unsafe { *out = buf };
                            let mut rw = F2AggLeafArgs::default()
                                .ws_arr([5])
                                .ss_arr([15, 2])
                                .ps([r.rows]);
                            let _ = unsafe { call_c(201, &mut rw, err) };
                            for i in 0..r.total as usize {
                                let mut row: CSiftF2MemberRow = unsafe { zeroed() };
                                let mut rd = F2AggLeafArgs::default()
                                    .ws_arr([5])
                                    .ss_arr([15, 3])
                                    .ps([r.rows, (&raw mut row).cast()])
                                    .us_arr([size_of::<CSiftF2MemberRow>() as u64]);
                                let _ = unsafe { call_c(201, &mut rd, err) };
                                unsafe { *buf.add(i) = row.id };
                            }
                        }
                    }
                    unsafe { *ok_out = true };
                }
                if !r.rows.is_null() {
                    let cl = unsafe {
                        F2AggLeafArgs::default()
                            .ws_arr([5])
                            .ss_arr([15, 4])
                            .ps([r.rows])
                            .qc(201)
                    };
                }
                let mut mu = F2AggLeafArgs::ws(5, 0).ps([(&raw mut r.mem).cast()]);
                unsafe { call_a(A_MEM_TRACKER, &mut mu, ptr::null_mut()) };
                mu.w[0] = 1;
                unsafe { call_a(A_MEM_TRACKER, &mut mu, ptr::null_mut()) };
                unsafe {
                    pg_mcxt_switch(old);
                    sift_host_pg_mcxt_delete(cx.cast(), ptr::null_mut());
                }
            }
            if !is_table {
                let tc = unsafe { F2AggLeafArgs::ws(6, 0).ps([heap]).qa(A_REL_OPEN_CLOSE) };
            }
        }
    }
    if snap.is_null() && !use_snap.is_null() {
        let ur = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 5, 12, &[use_snap]) };
    }
    st
}
