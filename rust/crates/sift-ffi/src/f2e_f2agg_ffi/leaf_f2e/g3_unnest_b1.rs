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
    A_ARRAY_OP, A_DATUM_OP, A_ERR_OP, A_FUNC_TZ_OP, A_NODE_UNPACK, A_REL_META, A_STORE_META,
    A_STR_NODE, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c, pg_list_len, pg_list_nth,
    pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec, CSiftAggXElem,
};
use crate::r3_aex_ffi::unnest_test::CSiftAggStreamIn;
use crate::r3_f2su_ffi::unnest_run::abi::{CSiftParPlan, CSiftStarPush, CUHeapIter, CUnRun};

const C_COLLATION_OID: u32 = 950;

pub(crate) unsafe fn u_pg_estate_open(
    u: *mut CUnRun,
    heap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &mut *u };
    let old = unsafe { pg_mcxt_current() };
    let mut ce = F2AggLeafArgs::ws(0, 15);
    let st = unsafe { call_c(203, &mut ce, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    ur.estate = ce.p[0];
    let mut ei = F2AggLeafArgs::ws(2, 22).ps([ur.estate]);
    unsafe { call_b(108, &mut ei, err) };
    unsafe { pg_mcxt_switch(ei.p[0].cast()) };
    let sp = unsafe { &*ur.spec };
    // `SiftAggExec.heap_qual` is field index 4 (offset 32) in `src/agg/pg_exec.h`.
    ur.hqual = unsafe { *sp.exec.cast::<*mut c_void>().add(4) };
    let mut rm = F2AggLeafArgs::default().ps([heap]);
    let mut st = unsafe { call_a(A_REL_META, &mut rm, err) };
    if st == SiftStatus::Ok {
        let mut sl = F2AggLeafArgs::ws(9, 15).ps([rm.p[1]]);
        st = unsafe { call_c(200, &mut sl, err) };
        ur.hrow = sl.p[0];
    }
    if st == SiftStatus::Ok {
        let mut ec = F2AggLeafArgs::ws(0, 17).ps([ur.spec.cast_mut().cast()]);
        st = unsafe { call_c(203, &mut ec, err) };
        ur.econtext = ec.p[0];
    }
    unsafe { pg_mcxt_switch(old) };
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_prep_in_estate(
    es: *mut c_void,
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 0 {
        let (st, r) = unsafe { F2AggLeafArgs::ws(0, 18).ps([a0, b0]).run_c(203, err) };
        if st == SiftStatus::Ok {
            unsafe { *out = r.p[0] };
        }
        return st;
    }
    let (_, ei) = unsafe { F2AggLeafArgs::ws(2, 22).ps([es]).run_b(108, err) };
    let old = unsafe { pg_mcxt_switch(ei.p[0].cast()) };
    let mut a = F2AggLeafArgs::default();
    a.s[0] = if op == 1 { 19 } else { 20 };
    a.p[0] = a0;
    a.p[1] = if op == 1 { es } else { b0 };
    a.p[2] = es;
    a.p[3] = c0;
    let st = unsafe { call_c(203, &mut a, err) };
    unsafe { pg_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_free_exec(
    es: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    rec: *mut c_void,
) {
    for (op, w, s, p) in [
        (200u32, 9u32, 16i32, slot),
        (201, 2, 15, ec),
        (203, 0, 16, es),
        (203, 0, 21, rec),
    ] {
        if !p.is_null() {
            let _ = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(op, w, s, &[p]) };
        }
    }
}

pub(crate) unsafe fn u_pg_row_tests_open(
    u: *mut CUnRun,
    cb: unsafe extern "C" fn(
        *mut c_void,
        *const crate::r3_f2su_ffi::unnest_run::abi::CSiftAggCol,
    ) -> c_int,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 22).ps([u.cast(), cb as usize as *mut c_void, arg]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_row_tests_eval(
    u: *mut CUnRun,
    in_p: *const CSiftAggStreamIn,
    rem: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 23)
        .ws_arr([0, rem])
        .ps([u.cast(), in_p.cast_mut().cast()]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_kexpr_var(ke: *mut c_void) -> c_int {
    let mut pv = F2AggLeafArgs::ws(2, 4).ps([ke]);
    if unsafe { call_b(104, &mut pv, ptr::null_mut()) } != SiftStatus::Ok
        || !pv.b[0]
        || unsafe { pg_list_len(pv.p[1]) } != 1
    {
        return -1;
    }
    let vu = unsafe {
        F2AggLeafArgs::default()
            .ps([unsafe { pg_list_nth(pv.p[1], 0) }])
            .qa(A_NODE_UNPACK)
    };
    vu.s[2] - 1
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_kexpr_open(
    cx: *mut c_void,
    ke: *mut c_void,
    it: u32,
    pg_out: *mut *mut c_void,
    vx_out: *mut c_void,
    kt: *mut u32,
    tl: *mut i16,
    tbv: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { pg_mcxt_switch(cx.cast()) };
    let mut pv = F2AggLeafArgs::ws(2, 4).ps([ke]);
    let mut st = unsafe { call_b(104, &mut pv, err) };
    let mut pin = crate::r3_f2as_ffi::agg_two_core_ffi::abi::CSiftAggPgIn {
        typid: it,
        scale: 0,
    };
    let mut op = F2AggLeafArgs::default();
    if st == SiftStatus::Ok {
        op.w[0] = 2;
        op.s[0] = 3;
        op.s[1] = 1;
        op.p[0] = cx;
        op.p[2] = ke;
        op.p[3] = pv.p[1];
        op.p[4] = (&raw mut pin).cast();
        st = unsafe { call_c(202, &mut op, err) };
    }
    if st == SiftStatus::Ok {
        let mut et = F2AggLeafArgs::ws(3, 0).ps([ke]);
        st = unsafe { call_a(A_NODE_UNPACK, &mut et, err) };
        let mut bt = F2AggLeafArgs::default().ws_arr([0, et.w[0]]);
        if st == SiftStatus::Ok {
            st = unsafe { call_a(A_TYPE_OP, &mut bt, err) };
        }
        let restype = bt.w[0];
        if st == SiftStatus::Ok {
            let pgr = op.p[0].cast::<crate::r3_core_ffi::expr_eval_ffi::CSiftAggPgExpr>();
            unsafe { (*pgr).restype = restype };
            let mut vx = F2AggLeafArgs::ws(0, 24).ps([vx_out, cx]);
            st = unsafe { call_c(203, &mut vx, err) };
        }
        if st == SiftStatus::Ok {
            let native = unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_type_native(restype) };
            let vt = unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_result_vec_type(restype) };
            unsafe { *kt = if native { vt } else { SVEC_DATUM } };
            let mut ti = F2AggLeafArgs::default().ws_arr([3, restype]);
            st = unsafe { call_a(A_TYPE_OP, &mut ti, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *tl = ti.s[0] as i16;
                    *tbv = ti.b[0];
                    *pg_out = op.p[0];
                }
            }
        }
    }
    unsafe { pg_mcxt_switch(old) };
    st
}

pub(crate) unsafe fn u_pg_pgexpr_derive(
    pg: *mut c_void,
    in_p: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(2, 3).ps([pg, in_p.cast_mut().cast(), bs.cast_mut().cast(), out]);
    unsafe { call_b(104, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_json_exc(
    typid: u32,
    jcast: bool,
    pay: *const c_char,
    len: u32,
    cx: *mut c_void,
    mode: c_int,
    cls: c_int,
    fin: f64,
    res_out: *mut c_int,
    iout: *mut i64,
    fout: *mut f64,
    tout: *mut *const c_char,
    tlen: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([3, typid, len])
        .bs_arr([jcast])
        .ss_arr([mode, 0, cls])
        .fs_arr([fin])
        .ps([pay.cast_mut().cast(), cx]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok && mode != 1 {
        unsafe {
            if !res_out.is_null() {
                *res_out = a.s[1];
            }
            if a.s[1] == 1 {
                if mode == 2 && !iout.is_null() {
                    *iout = a.i[0];
                } else if mode == 0 {
                    if cls == SAGG_C_F64 as c_int && !fout.is_null() {
                        *fout = a.f[0];
                    } else if cls == SAGG_C_TEXT as c_int {
                        if !tout.is_null() {
                            *tout = a.p[2].cast();
                        }
                        if !tlen.is_null() {
                            *tlen = a.w[3];
                        }
                    } else if !iout.is_null() {
                        *iout = a.i[0];
                    }
                }
            }
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_member_meta(
    spec: *const CSiftAggSpec,
    jmember: c_int,
    length: bool,
    path_out: *mut *mut c_void,
    nm_out: *mut *const c_void,
    key_out: *mut *const c_char,
    klen_out: *mut c_int,
) {
    let a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qc(203, 4, jmember, &[spec.cast_mut().cast()])
    };
    let path = a.p[0];
    let key: *const c_char = if length {
        c"".as_ptr()
    } else {
        let sv = unsafe {
            F2AggLeafArgs::default()
                .ps([unsafe { pg_list_nth(path, pg_list_len(path) - 1) }])
                .qa(A_STR_NODE)
        };
        sv.p[0].cast()
    };
    unsafe {
        *path_out = path;
        *nm_out = a.p[1];
        *key_out = key;
        *klen_out = CStr::from_ptr(key).to_bytes().len() as c_int;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_doc_payload(
    u: *mut CUnRun,
    i: c_int,
    tid: u64,
    from_slot: bool,
    pay_out: *mut *const c_char,
    len_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &mut *u };
    let old = unsafe { pg_mcxt_switch(ur.bcx.cast()) };
    let c = unsafe { &*ur.cols.add(i as usize) };
    let jb = if from_slot {
        let slot = unsafe { *(&raw const ur.vet).cast::<*mut c_void>().add(3) };
        let mut ga = F2AggLeafArgs::default()
            .ws_arr([2])
            .ss_arr([7, i32::from(c.heap_att)])
            .ps([slot]);
        let st = unsafe { call_c(201, &mut ga, err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        if ga.b[0] {
            ptr::null_mut()
        } else {
            let mut dj = F2AggLeafArgs::ws(7, 0).us_arr([ga.u[0]]);
            let st = unsafe { call_a(A_DATUM_OP, &mut dj, err) };
            if st != SiftStatus::Ok {
                unsafe { pg_mcxt_switch(old) };
                return st;
            }
            dj.p[0]
        }
    } else {
        let mut dc = F2AggLeafArgs::default()
            .ss_arr([28, i32::from(c.heap_att)])
            .us_arr([tid])
            .ps([u.cast(), ur.bcx]);
        let st = unsafe { call_c(203, &mut dc, err) };
        if st != SiftStatus::Ok {
            unsafe { pg_mcxt_switch(old) };
            return st;
        }
        dc.p[0]
    };
    let mut found = false;
    let mut st = SiftStatus::Ok;
    if !jb.is_null() {
        // `VARSIZE(jb)` = `(*(u32*)jb) >> 2` (standard 4-byte PG varlena after DatumGetJsonbP!).
        let vsz = (unsafe { *jb.cast::<u32>() }) >> 2;
        let mut pm = F2AggLeafArgs::ws(0, 29)
            .ws_arr([0, vsz])
            .ps([jb, c.path, ur.bcx]);
        st = unsafe { call_c(203, &mut pm, err) };
        if st == SiftStatus::Ok && pm.b[0] {
            found = true;
            unsafe {
                *pay_out = pm.p[3].cast();
                *len_out = pm.w[2];
            }
        }
    }
    unsafe {
        *found_out = found;
        pg_mcxt_switch(old);
    }
    st
}

pub(crate) unsafe fn u_pg_json_arr_len(
    pay: *const c_char,
    len: u32,
    cx: *mut c_void,
    raise: bool,
    n_out: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, if raise { 31 } else { 30 })
        .ws_arr([0, len])
        .ps([pay.cast_mut().cast(), cx]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok && !raise {
        unsafe {
            *n_out = a.i[0];
            *ok_out = a.b[0];
        }
    }
    st
}

#[repr(C)]
struct CSiftScopeWeightEntry {
    member: usize,
    count: u32,
    _pad: u32,
}

#[repr(C)]
struct CSiftScopeWeightsPrefix {
    col: crate::agg_exec_f2_ffi::expr_str::CSiftAggCol,
    cmp: *mut c_void,
    hash: *mut c_void,
    entries: *const CSiftScopeWeightEntry,
    mask: u32,
    typlen: i16,
    byval: bool,
    sorted: *const i64,
    nsorted: u32,
}

pub(crate) unsafe fn u_pg_scope_row_wanted(
    w: *const c_void,
    member: *const CSiftVec,
    row: u16,
    err: *mut SiftErrBuf,
) -> bool {
    let wr = unsafe { &*w.cast::<CSiftScopeWeightsPrefix>() };
    let mut vd = F2AggLeafArgs::ws(0, 32)
        .ws_arr([0, u32::from(row), wr.col.typid])
        .ps([member.cast_mut().cast()]);
    if unsafe { call_c(203, &mut vd, err) } != SiftStatus::Ok || vd.b[0] {
        return false;
    }
    let v = vd.u[0] as usize;
    let mut idx = if wr.hash.is_null() {
        let mut x = v as u64;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51afd7ed558ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
        x ^= x >> 33;
        (x as u32) & wr.mask
    } else {
        let mut fc = F2AggLeafArgs::default()
            .ws_arr([0, C_COLLATION_OID])
            .ps([wr.hash])
            .us_arr([v as u64]);
        if unsafe { call_a(A_FUNC_TZ_OP, &mut fc, err) } != SiftStatus::Ok {
            return false;
        }
        fc.w[0] & wr.mask
    };
    loop {
        let e = unsafe { &*wr.entries.add(idx as usize) };
        if e.count == 0 {
            break;
        }
        let eq = if wr.hash.is_null() {
            e.member == v
        } else {
            let mut fc = F2AggLeafArgs::default()
                .ws_arr([2, C_COLLATION_OID])
                .ps([wr.cmp])
                .us_arr([e.member as u64, v as u64]);
            if unsafe { call_a(A_FUNC_TZ_OP, &mut fc, err) } != SiftStatus::Ok {
                return false;
            }
            fc.s[0] == 0
        };
        if eq {
            break;
        }
        idx = (idx + 1) & wr.mask;
    }
    let wanted = unsafe { (*wr.entries.add(idx as usize)).count != 0 };
    if !wr.byval && unsafe { (*member).r#type } != SVEC_DATUM {
        unsafe { pg_pfree(v as *mut c_void) };
    }
    wanted
}
