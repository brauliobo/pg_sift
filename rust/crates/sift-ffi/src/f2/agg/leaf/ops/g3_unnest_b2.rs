//! Rust leaf wrappers & migrated orchestration for `r3_f2su_ffi::unnest_*` (part B, replacing `f2_agg_pg_unnest.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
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

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValue};
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ARRAY_OP, A_DATUM_OP, A_ERR_OP, A_FUNC_TZ_OP, A_REL_META, A_STORE_META, A_STR_NODE,
    A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c, pg_list_len, pg_list_nth, pg_mcxt_current,
    pg_mcxt_switch, pg_pfree,
};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXElem,
};
use crate::r3_aex_ffi::unnest_test::CSiftAggStreamIn;
use crate::r3_f2su_ffi::unnest_run::abi::{CSiftParPlan, CSiftStarPush, CUHeapIter, CUnRun};

use crate::f2::agg::consts::C_COLLATION_OID;

pub(crate) unsafe fn u_pg_heap_fetch_qual(
    u: *mut CUnRun,
    tid: u64,
    found_out: *mut bool,
    kept_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &mut *u };
    let mut ft = F2AggLeafArgs::ws(10, 0)
        .us_arr([tid])
        .ps([(&raw mut ur.vet).cast()]);
    let st = unsafe { call_b(100, &mut ft, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { *found_out = ft.b[0] };
    if !ur.econtext.is_null() {
        let vet_slot = unsafe { *(&raw const ur.vet).cast::<*mut c_void>().add(3) };
        let mut cp = F2AggLeafArgs::ws(9, 17)
            .bs_arr([true])
            .ps([ur.hrow, vet_slot]);
        let st = unsafe { call_c(200, &mut cp, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut se = F2AggLeafArgs::ws(9, 21).ps([ur.econtext, cp.p[0]]);
        unsafe { call_c(200, &mut se, err) };
        // Copy `tts_tid` (ItemPointerData, 6 bytes) — keep exact via `leaf_c` or `ExecCopySlot` already copies `tts_tid`!
        let mut rs = F2AggLeafArgs::ws(9, 20).ps([ur.econtext]);
        unsafe { call_c(200, &mut rs, err) };
    }
    if ur.hqual.is_null() {
        unsafe { *kept_out = true };
        return SiftStatus::Ok;
    }
    let mut qv = F2AggLeafArgs::ws(9, 19).ps([ur.hqual, ur.econtext]);
    let st = unsafe { call_c(200, &mut qv, err) };
    if st == SiftStatus::Ok {
        unsafe { *kept_out = qv.b[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_try_col_read(
    u: *mut CUnRun,
    p: c_int,
    row: u32,
    read_fn: unsafe extern "C" fn(*mut CUnRun, c_int, u32, *mut SiftErrBuf) -> SiftStatus,
    ed_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ps([u.cast(), ed_out.cast(), read_fn as usize as *mut c_void])
        .ss_arr([p])
        .ws_arr([row]);
    unsafe { call_c(205, &mut a, err) }
}

pub(crate) unsafe fn u_pg_heap_open(
    u: *mut CUnRun,
    s: c_int,
    h: *mut CUHeapIter,
    catch_err: bool,
    ferr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &*u };
    let ust = &ur.st[s as usize];
    let (d, isnull) = if !ust.arr.is_null() {
        let mut ev = F2AggLeafArgs::ws(2, 5).ps([ust.arr, ur.econtext]);
        let st = unsafe { call_c(201, &mut ev, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        (ev.u[0], ev.b[0])
    } else {
        let vet_slot = unsafe { *(&raw const ur.vet).cast::<*mut c_void>().add(3) };
        let (st, dv, nl) = unsafe {
            crate::f2e_f2agg_ffi::leaf_bridge::pg_slot_getattr(
                vet_slot,
                i32::from(ust.heap_att),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        (dv, nl)
    };
    unsafe {
        *h = CUHeapIter {
            st: &raw const ur.st[s as usize],
            it: ptr::null_mut(),
            done: isnull,
            _pad: [0; 7],
        };
    }
    if !isnull {
        if !ust.rec.is_null() {
            let mut ro = F2AggLeafArgs::ws(0, 33).us_arr([d]).ps([
                ust.rec,
                unsafe { *(&raw const ur.rmt).cast::<*mut c_void>().add(1) },
                if catch_err {
                    ferr.cast()
                } else {
                    ptr::null_mut()
                },
            ]);
            return unsafe { call_c(203, &mut ro, err) };
        }
        let el = unsafe { &*ust.el };
        let mut ai = F2AggLeafArgs::default()
            .ws_arr([4, el.r#type])
            .ss_arr([i32::from(ust.typlen), i32::from(ust.typalign)])
            .bs_arr([ust.typbyval])
            .us_arr([d]);
        let st = unsafe { call_a(A_ARRAY_OP, &mut ai, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { (*h).it = ai.p[0] };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_heap_next(
    u: *mut CUnRun,
    h: *mut CUHeapIter,
    ev: *mut CSiftVec,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &*u };
    let hr = unsafe { &*h };
    let ust = unsafe {
        &*hr.st
            .cast::<crate::r3_f2su_ffi::unnest_run::abi::CUnStream>()
    };
    if !ust.rec.is_null() {
        let mut rn = F2AggLeafArgs::ws(0, 34).ps([ust.rec, ur.ccx, ev.cast()]);
        let st = unsafe { call_c(203, &mut rn, err) };
        if st == SiftStatus::Ok {
            unsafe { *n_out = rn.w[0] };
        }
        return st;
    }
    let el_type = unsafe { (*ust.el).r#type };
    let is_str = ust.etype[0] == SVEC_STRVIEW;
    let ev0 = unsafe { &mut *ev };
    let mut n = 0u32;
    while n < SIFT_VEC_LEN as u32 {
        let mut it = F2AggLeafArgs::ws(5, 0).ps([hr.it]);
        let st = unsafe { call_a(A_ARRAY_OP, &mut it, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if !it.b[0] {
            break;
        }
        if !it.b[1] {
            unsafe { *ev0.valid.add((n >> 6) as usize) |= 1u64 << (n & 63) };
            if is_str {
                let mut dt = F2AggLeafArgs::ws(3, 0).us_arr([it.u[0]]);
                let st = unsafe { call_a(A_DATUM_OP, &mut dt, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe {
                    *ev0.data.cast::<CSiftStrView>().add(n as usize) =
                        crate::agg_exec_f2_ffi::expr_str::sift_vx_strview(dt.p[0].cast(), dt.w[0]);
                }
            } else {
                let v = if el_type == INT2OID {
                    i64::from(it.u[0] as i16)
                } else if el_type == INT4OID {
                    i64::from(it.u[0] as i32)
                } else {
                    it.u[0] as i64
                };
                unsafe { *ev0.data.cast::<i64>().add(n as usize) = v };
            }
        }
        n += 1;
    }
    unsafe { *n_out = n };
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_heap_late_keep(
    u: *mut CUnRun,
    ev: *mut CSiftVec,
    nel: u32,
    keep_out: *mut *const u64,
    late_out: *mut *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        F2AggLeafArgs::ws(0, 35)
            .ws_arr([0, nel])
            .ps([u.cast(), ev.cast(), late_out.cast()]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *keep_out = a.p[0].cast() };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_emit_late(
    u: *mut CUnRun,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    ferr: *mut c_void,
    kind: c_int,
    estg: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([36, kind, estg])
        .ws_arr([0, row])
        .ps([
            u.cast(),
            fact.cast_mut().cast(),
            ev.cast_mut().cast(),
            read.cast_mut().cast(),
            ferr,
        ]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_pipe_gated(
    u: *mut CUnRun,
    g: *mut CSiftAggPipeGate,
    read: *const *mut c_void,
    set_raise: bool,
    run_fn: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    run_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(1, 0).bs_arr([set_raise]).ps([
        u.cast(),
        g.cast(),
        read.cast_mut().cast(),
        run_fn as usize as *mut c_void,
        run_arg,
    ]);
    unsafe { call_c(203, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_heap_val(
    es: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    att: i16,
    t: u32,
    valid_out: *mut bool,
    iout: *mut i64,
    fout: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (d, isnull) = if !es.is_null() {
        let mut ev = F2AggLeafArgs::ws(2, 5).ps([es, ec]);
        let st = unsafe { call_c(201, &mut ev, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        (ev.u[0], ev.b[0])
    } else {
        let mut ga = F2AggLeafArgs::default()
            .ws_arr([2])
            .ss_arr([7, i32::from(att)])
            .ps([slot]);
        let st = unsafe { call_c(201, &mut ga, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        (ga.u[0], ga.b[0])
    };
    unsafe { *valid_out = !isnull };
    if !isnull {
        unsafe {
            if !es.is_null() {
                *iout = i64::from((d & 0xFF) != 0);
            } else if t == FLOAT8OID {
                *fout = f64::from_bits(d);
            } else if t == INT2OID {
                *iout = i64::from(d as i16);
            } else if t == INT4OID {
                *iout = i64::from(d as i32);
            } else {
                *iout = d as i64;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_recfn_values(
    rec: *mut c_void,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    nel: u32,
    late: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 37)
        .ws_arr([0, nel])
        .ps([rec, cx, ev.cast(), late.cast()]);
    unsafe { call_c(203, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_row_test_one(
    tests: *mut c_void,
    k: c_int,
    ev: *const CSiftVec,
    nel: u32,
    outer: *const CSiftVec,
    fv: *const CSiftVec,
    row: u32,
    late: *const *mut c_void,
    catch_err: bool,
    ferr: *mut *mut c_void,
    yes_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([38, k])
        .ws_arr([0, nel, row])
        .bs_arr([catch_err])
        .ps([
            tests,
            ev.cast_mut().cast(),
            outer.cast_mut().cast(),
            fv.cast_mut().cast(),
            late.cast_mut().cast(),
            ferr.cast(),
        ]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *yes_out = a.b[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_eval_param(
    es: *mut c_void,
    rhs: *const c_void,
    typid: *mut u32,
    val: *mut usize,
    isnull: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(2, 0).ps([es, rhs.cast_mut()]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ok_out = a.b[0];
            if a.b[0] {
                *typid = a.w[0];
                *val = a.u[0] as usize;
                *isnull = a.b[1];
            }
        }
    }
    st
}

pub(crate) unsafe fn u_pg_att_map(
    host: *mut c_void,
    store: *const c_void,
    varattno: c_int,
    bq: bool,
) -> i16 {
    let rm = unsafe { F2AggLeafArgs::default().ps([host]).qa(A_REL_META) };
    let natts = if !store.is_null() { rm.s[0] } else { rm.s[2] };
    if !store.is_null() {
        if varattno < 1 || varattno > natts {
            return 0;
        }
        let at = unsafe { F2AggLeafArgs::ws(9, varattno).ps([rm.p[1]]).qa(A_REL_META) };
        return if !at.b[2] { varattno as i16 } else { 0 };
    }
    if !bq {
        return if varattno >= 1 && varattno <= natts {
            varattno as i16
        } else {
            0
        };
    }
    let indkeys: *const i16 = rm.p[3].cast();
    for i in 0..natts {
        if i32::from(unsafe { *indkeys.add(i as usize) }) == varattno {
            return (i + 1) as i16;
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_op_strategy(
    host: *mut c_void,
    store: *const c_void,
    att: i16,
    opno: u32,
    text_def: bool,
    comm_out: *mut u32,
    strat_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !comm_out.is_null() {
        let mut cm = F2AggLeafArgs::default().ws_arr([8, opno]);
        let st = unsafe { call_a(A_TYPE_OP, &mut cm, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *comm_out = cm.w[0] };
    }
    let mut a = F2AggLeafArgs::default();
    if text_def {
        a.w[0] = 10;
        a.w[1] = TEXTOID;
        a.w[2] = opno;
        a.b[0] = true;
        let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
        if st == SiftStatus::Ok {
            unsafe { *strat_out = a.s[0] };
        }
        return st;
    }
    a.w[0] = 13;
    a.w[1] = opno;
    a.s[0] = i32::from(att);
    a.p[0] = host;
    a.p[1] = store.cast_mut();
    let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let fam = a.w[0];
    let mut strat = a.s[1];
    if strat == 0 && fam != 0 {
        let mut pr = F2AggLeafArgs::default()
            .ws_arr([10, fam, opno])
            .bs_arr([false, true]);
        let st = unsafe { call_a(A_TYPE_OP, &mut pr, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        strat = pr.s[0];
    }
    unsafe { *strat_out = strat };
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_get_opcode(opno: u32) -> u32 {
    let a = unsafe { F2AggLeafArgs::default().ws_arr([9, opno]).qa(A_TYPE_OP) };
    a.w[0]
}

pub(crate) unsafe fn u_pg_key_value_text(
    rv: usize,
    val: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 39)
        .us_arr([rv as u64])
        .ps([val.cast()]);
    unsafe { call_c(203, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_where_array_ops(
    mode: c_int,
    arr_in: usize,
    elemtype: u32,
    vals_in: *mut usize,
    nvals_in: c_int,
    et_out: *mut u32,
    vals_out: *mut *mut usize,
    nulls_out: *mut *mut bool,
    n_out: *mut c_int,
    arr_out: *mut usize,
    at_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    match mode {
        2 => {
            a.w[0] = 3;
            a.u[0] = arr_in as u64;
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *n_out = a.s[0] };
            }
            st
        }
        0 => {
            a.u[0] = arr_in as u64;
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *vals_out = a.p[0].cast();
                    *nulls_out = a.p[1].cast();
                    *n_out = a.s[0];
                    *et_out = a.w[0];
                }
            }
            st
        }
        _ => {
            let mut at = F2AggLeafArgs::default().ws_arr([2, elemtype]);
            let st = unsafe { call_a(A_TYPE_OP, &mut at, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe { *at_out = at.w[0] };
            if at.w[0] == 0 {
                return SiftStatus::Ok;
            }
            a.w[0] = 2;
            a.w[1] = elemtype;
            a.s[0] = nvals_in;
            a.p[0] = vals_in.cast();
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe { *arr_out = a.u[0] as usize };
            }
            st
        }
    }
}

pub(crate) unsafe fn u_pg_rel_meta(
    host: *mut c_void,
    store_io: *mut *const c_void,
    open_store: bool,
    td_out: *mut *mut c_void,
    hdrless_out: *mut bool,
    natts_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if open_store {
        let mut sm = F2AggLeafArgs::default().ps([host]).bs_arr([true]);
        let st = unsafe { call_a(A_STORE_META, &mut sm, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *store_io = sm.p[3] };
        if !hdrless_out.is_null() {
            unsafe { *hdrless_out = sm.b[2] };
        }
    } else if !hdrless_out.is_null() {
        let st_p = unsafe { *store_io };
        if st_p.is_null() {
            unsafe { *hdrless_out = false };
        } else {
            let mut sm = F2AggLeafArgs::default().ps([host]).bs_arr([true]);
            unsafe { call_a(A_STORE_META, &mut sm, err) };
            unsafe { *hdrless_out = sm.b[2] };
        }
    }
    let mut rm = F2AggLeafArgs::default().ps([host]);
    let st = unsafe { call_a(A_REL_META, &mut rm, err) };
    if st == SiftStatus::Ok {
        unsafe {
            if !td_out.is_null() {
                *td_out = rm.p[1];
            }
            if !natts_out.is_null() {
                *natts_out = if !(*store_io).is_null() {
                    rm.s[0]
                } else {
                    rm.s[2]
                };
            }
        }
    }
    st
}

pub(crate) unsafe fn u_pg_where_estate(u: *const CUnRun) -> *mut c_void {
    let a = unsafe {
        F2AggLeafArgs::ws(4, 0)
            .bs_arr([true])
            .ps([u.cast_mut().cast()])
            .qc(203)
    };
    a.p[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_elem_pushes<D>(
    x: *const CSiftAggExt,
    star: *mut c_void,
    eqs_out: *mut *const c_void,
    elem: *mut c_int,
    dim: *mut *const D,
    key: *mut c_int,
    push: *mut CSiftStarPush,
    npush_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 41).ps([
        x.cast_mut().cast(),
        star,
        elem.cast(),
        dim.cast(),
        key.cast(),
        push.cast(),
    ]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *eqs_out = a.p[0];
            *npush_out = a.s[1];
        }
    }
    st
}

pub(crate) unsafe fn u_pg_elem_leaf_pred(
    el: *const CSiftAggXElem,
    o: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        F2AggLeafArgs::ws(0, 40).ps([el.cast_mut().cast(), o.cast_mut(), p.cast(), v.cast()]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *n_out = a.s[1] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_par_setup(
    cx: *mut c_void,
    sh: *const c_void,
    pipe: *const CSiftAggPipe,
    plan_active: bool,
    nthreads: i32,
    ncols: i32,
    nel: i32,
    eused: u32,
    left: bool,
    state_bytes: usize,
    sink_bytes: usize,
    un_out: *mut *mut c_void,
    sink_out: *mut *mut c_void,
    ar_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { pg_mcxt_switch(cx.cast()) };
    let mut st = SiftStatus::Ok;
    if !plan_active {
        let mut a = F2AggLeafArgs::default()
            .ss_arr([42, nthreads, ncols, nel])
            .ws_arr([0, eused])
            .bs_arr([left])
            .ps([cx, sh.cast_mut(), pipe.cast_mut().cast()]);
        st = unsafe { call_c(203, &mut a, err) };
        if st == SiftStatus::Ok {
            unsafe { *un_out = a.p[0] };
        }
    }
    if st == SiftStatus::Ok {
        let mut a = F2AggLeafArgs::default()
            .ss_arr([43, nthreads])
            .us_arr([sink_bytes as u64])
            .ps([cx, sh.cast_mut()]);
        st = unsafe { call_c(203, &mut a, err) };
        if st == SiftStatus::Ok {
            unsafe { *sink_out = a.p[0] };
        }
    }
    if st == SiftStatus::Ok {
        let mut a = F2AggLeafArgs::default()
            .ss_arr([44, nthreads])
            .us_arr([state_bytes as u64])
            .ps([cx]);
        st = unsafe { call_c(203, &mut a, err) };
        if st == SiftStatus::Ok {
            unsafe { *ar_out = a.p[0] };
        }
    }
    unsafe { pg_mcxt_switch(old) };
    st
}

pub(crate) unsafe fn u_pg_gsink_finish(
    sink: *mut c_void,
    done: bool,
    fold_fn: unsafe extern "C" fn(*mut c_void, *const c_void),
    ctx: *mut c_void,
    kept_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        F2AggLeafArgs::ws(0, 45)
            .bs_arr([done])
            .ps([sink, fold_fn as usize as *mut c_void, ctx]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *kept_out = a.b[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_err_rethrow(
    rel: *mut c_void,
    we: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(3, 0).ps([rel, we.cast_mut()]);
    unsafe { call_a(A_ERR_OP, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_par_plan_scan(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    r: *const c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut CSiftParPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut is = F2AggLeafArgs::ws(5, 17).ps([heap, index, snap]);
    let st = unsafe { call_c(201, &mut is, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let scan = is.p[0];
    let mut rs = F2AggLeafArgs::ws(1, 26).ps([scan]);
    let mut st = unsafe { call_b(108, &mut rs, err) };
    if st == SiftStatus::Ok {
        let mut pp = F2AggLeafArgs::ws(0, 46).us_arr([bytes as u64]).ps([
            scan,
            r.cast_mut(),
            out.cast(),
            emit.cast_mut(),
            arg,
        ]);
        st = unsafe { call_c(203, &mut pp, err) };
    }
    let _es = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(201, 5, 18, &[scan]) };
    st
}
