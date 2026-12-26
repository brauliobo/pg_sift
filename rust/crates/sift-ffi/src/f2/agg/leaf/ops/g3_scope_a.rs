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

#[allow(unused_imports)]
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::agg::consts::C_COLLATION_OID;
use crate::f2::agg::consts::INT4_LESS_OP;
use crate::f2::agg::consts::SIFT_SERVE_DELTA_CUBE;

#[repr(C)]
pub struct F2sMergePgCtx {
    pub cx: *mut HostMemCtx,
    pub buffer: *mut HostMemCtx,
    pub grp_cx: *mut HostMemCtx,
    pub compare: *mut c_void,
    pub key_lt: u32,
    pub sort: *mut c_void,
    pub desc: *mut c_void,
    pub put: *mut c_void,
    pub get: *mut c_void,
}

pub(crate) unsafe fn f2s_pg_state_tail(st: *mut c_void) -> *mut CScopeStateTail {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 0, 0, &[st]) };
    a.p[0].cast()
}

pub(crate) unsafe fn f2s_pg_scope_view(
    sc: *const c_void,
    ptrs: *mut *const c_void,
    shape: *mut SiftScopeShapeC,
    ints: *mut i32,
) {
    let _a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qc(
            201,
            1,
            0,
            &[sc.cast_mut(), ptrs.cast(), shape.cast(), ints.cast()],
        )
    };
}

pub(crate) unsafe fn f2s_pg_phase_visit(id: u32) {
    if id < 10 {
        let _a = unsafe { F2AggLeafArgs::ws(0, 50 + (id as i32)).qa(A_STAT_PHASE) };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_state_op(
    st: *mut c_void,
    op: i32,
    v: *mut Datum,
    n: *mut bool,
    i0: i32,
    f0: bool,
    f1: bool,
    s_out: *mut *const c_char,
    oid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = F2AggLeafArgs::default().ps([st]);
    unsafe { call_c(201, &mut m, err) };
    let tail: *mut CScopeStateTail = m.p[0].cast();
    let scan_slot = m.p[8];
    if op == 1 {
        let mut sl = F2AggLeafArgs::ws(2, 21).ps([scan_slot]);
        unsafe { call_c(201, &mut sl, err) };
        let mut at = F2AggLeafArgs::ws(9, i0 + 1).ps([sl.p[2]]);
        unsafe { call_a(A_REL_META, &mut at, err) };
        unsafe { *oid_out = at.w[0] };
        return SiftStatus::Ok;
    }
    if op == 2 {
        let mut r = F2AggLeafArgs::ws(3, 11).bs_arr([f0, f1]);
        unsafe { call_c(201, &mut r, err) };
        unsafe { *s_out = r.p[0].cast() };
        return SiftStatus::Ok;
    }
    let tr = unsafe { &mut *tail };
    if op == 0 {
        let old = unsafe { pg_mcxt_switch(tr.rcx.cast()) };
        let mut sl = F2AggLeafArgs::ws(2, 21).ps([scan_slot]);
        unsafe { call_c(201, &mut sl, err) };
        let td = sl.p[2];
        if tr.ts.is_null() {
            let mut ts = F2AggLeafArgs::ws(2, 16);
            let st1 = unsafe { call_c(201, &mut ts, err) };
            if st1 != SiftStatus::Ok {
                unsafe { pg_mcxt_switch(old) };
                return st1;
            }
            tr.ts = ts.p[0];
            let mut mk = F2AggLeafArgs::ws(9, 15).bs_arr([true]).ps([td]);
            let st2 = unsafe { call_c(200, &mut mk, err) };
            if st2 != SiftStatus::Ok {
                unsafe { pg_mcxt_switch(old) };
                return st2;
            }
            tr.ts_slot = mk.p[0];
        }
        let mut pv = F2AggLeafArgs::ws(2, 17).ps([tr.ts, td, v.cast(), n.cast()]);
        let st3 = unsafe { call_c(201, &mut pv, err) };
        if st3 == SiftStatus::Ok {
            tr.nrows += 1;
            if (tr.nrows & 255) == 0 && tr.mt_init {
                let mut mu = F2AggLeafArgs::ws(5, 0).ps([(&raw mut tr.mt).cast()]);
                unsafe { call_a(A_MEM_TRACKER, &mut mu, err) };
            }
        }
        unsafe { pg_mcxt_switch(old) };
        return st3;
    }
    if op == 3 && !tr.mt_init {
        let mut mi = F2AggLeafArgs::default()
            .ps([
                (&raw mut tr.mt).cast(),
                c"agg_scope_summary".as_ptr().cast_mut().cast(),
                tr.rcx,
            ])
            .ss_arr([SIFT_BUDGET_WORK_MEM, 1, 1]);
        let st1 = unsafe { call_a(A_MEM_TRACKER, &mut mi, err) };
        if st1 != SiftStatus::Ok {
            return st1;
        }
        tr.mt_init = true;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_merge_op(
    ptr_io: *mut *mut c_void,
    op: i32,
    flag: bool,
    key_type: u32,
    key_len: *mut i16,
    key_byval: *mut bool,
    p_out: *mut *mut c_void,
    sz_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mc: *mut F2sMergePgCtx = if ptr_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ptr_io).cast() }
    };
    if op == 0 {
        if !mc.is_null() {
            let r = unsafe { &*mc };
            if !r.sort.is_null() {
                let mut a = F2AggLeafArgs::ws(9, 13).ps([r.sort]);
                unsafe { call_c(200, &mut a, ptr::null_mut()) };
                a.s[0] = 16;
                a.p[0] = r.put;
                unsafe { call_c(200, &mut a, ptr::null_mut()) };
                a.p[0] = r.get;
                unsafe { call_c(200, &mut a, ptr::null_mut()) };
                let _ft = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 2, 13, &[r.desc]) };
            }
            unsafe { sift_host_pg_mcxt_delete(r.cx.cast(), ptr::null_mut()) };
        }
        return SiftStatus::Ok;
    }
    if op == 1 {
        let r = unsafe { &*mc };
        unsafe {
            *p_out = r.buffer.cast();
            *p_out.add(1) = r.grp_cx.cast();
            *p_out.add(2) = r.compare;
        }
        return SiftStatus::Ok;
    }
    if op == 2 {
        let mut c1 = F2AggLeafArgs::default().ps([
            ptr::null_mut(),
            c"sift scope merge".as_ptr().cast_mut().cast(),
        ]);
        let st = unsafe { call_a(A_MCXT_CREATE, &mut c1, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let cx: *mut HostMemCtx = c1.p[0].cast();
        let m: *mut F2sMergePgCtx =
            unsafe { pg_mcxt_alloc(cx, size_of::<F2sMergePgCtx>(), 0, true, err) }.cast();
        if m.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut c2 = F2AggLeafArgs::default().ps([
            cx.cast(),
            c"sift scope buffered rows".as_ptr().cast_mut().cast(),
        ]);
        let st = unsafe { call_a(A_MCXT_CREATE, &mut c2, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut mb = F2AggLeafArgs::default()
            .ws_arr([6])
            .ss_arr([SIFT_BUDGET_WORK_MEM, 1, 2]);
        unsafe { call_a(A_MEM_TRACKER, &mut mb, err) };
        unsafe {
            (*m).cx = cx;
            (*m).buffer = c2.p[0].cast();
            *sz_out = mb.u[0] as usize;
            *key_len = 0;
            *key_byval = true;
        }
        if flag {
            let mut tc = F2AggLeafArgs::default().ws_arr([6, key_type]);
            let st = unsafe { call_a(A_TYPE_OP, &mut tc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut ti = F2AggLeafArgs::default().ws_arr([3, key_type]);
            let st = unsafe { call_a(A_TYPE_OP, &mut ti, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe {
                (*m).compare = tc.p[0];
                (*m).key_lt = tc.w[0];
                *key_len = ti.s[0] as i16;
                *key_byval = ti.b[0];
            }
        }
        unsafe { *ptr_io = m.cast() };
        return SiftStatus::Ok;
    }
    if op == 3 {
        let r = unsafe { &mut *mc };
        let old = unsafe { pg_mcxt_switch(r.cx) };
        let mut td_a = F2AggLeafArgs::default()
            .ws_arr([2])
            .ss_arr([9, if flag { 3 } else { 2 }]);
        let st = unsafe { call_c(201, &mut td_a, err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        r.desc = td_a.p[0];
        let mut c = 0i32;
        if flag {
            c += 1;
            let mut e = F2AggLeafArgs::default()
                .ws_arr([2, key_type])
                .ss_arr([10, c, -1])
                .ps([r.desc, c"key".as_ptr().cast_mut().cast()]);
            let _ = unsafe { call_c(201, &mut e, err) };
        }
        c += 1;
        let mut e = F2AggLeafArgs::default()
            .ws_arr([2, INT4OID])
            .ss_arr([10, c, -1])
            .ps([r.desc, c"month".as_ptr().cast_mut().cast()]);
        let _ = unsafe { call_c(201, &mut e, err) };
        c += 1;
        e.s[1] = c;
        e.w[1] = BYTEAOID;
        e.p[1] = c"state".as_ptr().cast_mut().cast();
        let _ = unsafe { call_c(201, &mut e, err) };
        let mut fin = F2AggLeafArgs::ws(2, 12).ps([r.desc]);
        let _ = unsafe { call_c(201, &mut fin, err) };
        let cols: [i16; 2] = [1, 2];
        let ops: [u32; 2] = [if flag { r.key_lt } else { INT4_LESS_OP }, INT4_LESS_OP];
        let coll: [u32; 2] = [if flag { C_COLLATION_OID } else { 0 }, 0];
        let nf: [bool; 2] = [false, false];
        let env = unsafe { F2AggLeafArgs::default().qa(23) };
        let wm = (env.s[0] / 2).max(64);
        let mut ts = F2AggLeafArgs::default()
            .ws_arr([9])
            .ss_arr([8, if flag { 2 } else { 1 }, wm, 0])
            .ps([
                r.desc,
                cols.as_ptr().cast_mut().cast(),
                ops.as_ptr().cast_mut().cast(),
                coll.as_ptr().cast_mut().cast(),
                nf.as_ptr().cast_mut().cast(),
            ]);
        let st = unsafe { call_c(200, &mut ts, err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        r.sort = ts.p[0];
        let mut mk = F2AggLeafArgs::ws(9, 15).bs_arr([false]).ps([r.desc]);
        let _ = unsafe { call_c(200, &mut mk, err) };
        r.put = mk.p[0];
        mk.p[0] = r.desc;
        mk.b[0] = true;
        let _ = unsafe { call_c(200, &mut mk, err) };
        r.get = mk.p[0];
        let mut gc = F2AggLeafArgs::default().ps([
            r.cx.cast(),
            c"sift scope merge grp".as_ptr().cast_mut().cast(),
        ]);
        let st = unsafe { call_a(A_MCXT_CREATE, &mut gc, err) };
        r.grp_cx = gc.p[0].cast();
        unsafe { pg_mcxt_switch(old) };
        return st;
    }
    let r = unsafe { &*mc };
    let mut pf = F2AggLeafArgs::ws(9, 11).ps([r.sort]);
    unsafe { call_c(200, &mut pf, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_merge_sort_io(
    ptr_in: *mut c_void,
    is_put: bool,
    has_key: bool,
    key_io: *mut Datum,
    mo_io: *mut i32,
    pay_io: *mut *const u8,
    pay_len_io: *mut usize,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mc = unsafe { &*ptr_in.cast::<F2sMergePgCtx>() };
    if is_put {
        let plen = unsafe { *pay_len_io };
        let b = unsafe { pg_mcxt_alloc(mc.cx, 4 + plen, 0, false, err) };
        if b.is_null() {
            return SiftStatus::ErrOom;
        }
        // `SET_VARSIZE(b, VARHDRSZ + plen)` (little-endian PG 4-byte varlena header: `(len << 2)`).
        unsafe {
            *b.cast::<u32>() = ((4 + plen) as u32) << 2;
            if plen > 0 {
                ptr::copy_nonoverlapping(*pay_io, b.cast::<u8>().add(4), plen);
            }
        }
        let mut cl = F2AggLeafArgs::ws(9, 22).ps([mc.put]);
        unsafe { call_c(200, &mut cl, err) };
        let mut sl = F2AggLeafArgs::ws(2, 21).ps([mc.put]);
        unsafe { call_c(201, &mut sl, err) };
        let vals: *mut usize = sl.p[0].cast();
        let nulls: *mut bool = sl.p[1].cast();
        let mut c = 0usize;
        unsafe {
            if has_key {
                *vals.add(c) = *key_io;
                *nulls.add(c) = false;
                c += 1;
            }
            *vals.add(c) = (*mo_io as u32) as usize;
            *nulls.add(c) = false;
            c += 1;
            *vals.add(c) = b as usize;
            *nulls.add(c) = false;
        }
        let mut sv = F2AggLeafArgs::ws(9, 23).ps([mc.put]);
        unsafe { call_c(200, &mut sv, err) };
        let mut pt = F2AggLeafArgs::ws(9, 10).ps([mc.sort, mc.put]);
        let st = unsafe { call_c(200, &mut pt, err) };
        unsafe { pg_pfree(b) };
        return st;
    }
    let mut gt = F2AggLeafArgs::ws(9, 12).ps([mc.sort, mc.get]);
    let st = unsafe { call_c(200, &mut gt, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *got_out = gt.b[0] };
    if gt.b[0] {
        let mut c = 0i32;
        if has_key {
            c += 1;
            let (st, val, _) =
                unsafe { crate::f2e_f2agg_ffi::leaf_bridge::pg_slot_getattr(mc.get, c, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe { *key_io = val as usize };
        } else {
            unsafe { *key_io = 0 };
        }
        c += 1;
        let (st, mo_val, _) =
            unsafe { crate::f2e_f2agg_ffi::leaf_bridge::pg_slot_getattr(mc.get, c, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *mo_io = mo_val as i32 };
        c += 1;
        let (st, pay_val, _) =
            unsafe { crate::f2e_f2agg_ffi::leaf_bridge::pg_slot_getattr(mc.get, c, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut g3 = F2AggLeafArgs::default();
        g3.u[0] = pay_val;
        let mut dt = F2AggLeafArgs::ws(3, 0).us_arr([g3.u[0]]);
        let st = unsafe { call_a(A_DATUM_OP, &mut dt, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            *pay_io = dt.p[0].cast();
            *pay_len_io = dt.w[0] as usize;
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_datum_op(
    op: i32,
    fval: f64,
    lo: u64,
    hi: i64,
    i0: i32,
    i1: i32,
    k0: i64,
    s: *const c_char,
    out: *mut Datum,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    if op == 6 {
        a.w[0] = 5;
        return unsafe { call_a(A_ERR_OP, &mut a, err) };
    }
    if op == 7 {
        a.w[0] = 2;
        a.p[0] = s.cast_mut().cast();
        a.s[0] = i0;
        let st = unsafe { call_a(A_DATUM_OP, &mut a, err) };
        if st == SiftStatus::Ok {
            unsafe { *out = a.u[0] as usize };
        }
        return st;
    }
    a.w[0] = 4;
    a.s[0] = op;
    a.s[1] = i0;
    a.s[2] = i1;
    a.f[0] = fval;
    a.u[0] = lo;
    a.i[0] = hi;
    a.i[1] = k0;
    let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.u[0] as usize };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_tz_op(
    op: i32,
    a_in: i64,
    b_in: i32,
    c_in: i32,
    o0: *mut i64,
    o1: *mut i64,
    o2: *mut i64,
    oi: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    if op == -1 {
        a.w[0] = 1;
        unsafe { call_a(23, &mut a, ptr::null_mut()) };
        unsafe { *oi = i32::from(a.b[0]) };
        return SiftStatus::Ok;
    }
    a.w[0] = 5;
    a.s[0] = op;
    a.s[1] = b_in;
    a.s[2] = c_in;
    a.i[0] = a_in;
    if op == 4 && !o0.is_null() {
        a.i[1] = unsafe { *o0 };
    }
    let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            if op == 4 {
                *o1 = a.i[2];
            } else if op == 5 {
                *o0 = a.i[0];
                *o1 = a.i[1];
                *o2 = a.i[2];
            } else {
                *o0 = a.i[0];
            }
            if !oi.is_null() {
                *oi = a.s[0];
            }
        }
    }
    st
}
