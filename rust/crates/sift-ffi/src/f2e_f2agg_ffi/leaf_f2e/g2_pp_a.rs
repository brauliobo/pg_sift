//! Rust leaf wrappers & migrated orchestration for `preagg_core_ffi` (replacing `f2_agg_pg_preagg_proj.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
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

use crate::f2_part_l0_ffi::zone_verdict::SiftColValue;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ARRAY_OP, A_DATUM_OP, A_ENV_GLOBALS, A_EXPR_PRED, A_LIST_OP, A_MCXT_CREATE, A_MCXT_QUERY,
    A_MEM_ALLOC, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE, A_STAT_PHASE, A_STORE_META,
    A_STR_NODE, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, pg_mcxt_alloc, pg_pfree,
};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::{
    CPgEnvState, CPgNodeView, CPgPlanRelInfo, CPgRelInfo, CSiftDerivedBase, CSiftDerivedPredicate,
};
use crate::plan_pg_ffi::sift_agg_class;

const NOT_EXPR: i32 = 2;

unsafe extern "C" {
    fn sift_r3_pred_key_value_try(
        argtype: u32,
        typmod: i32,
        d: usize,
        out_v: *mut SiftColValue,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) unsafe fn sift_pg_pp_note_stat(which: c_int) {
    let mut a = F2AggLeafArgs::default();
    if which >= 100 && which < 111 {
        a.s[0] = which - 70; // 30..40 in unified phase_visit table
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    } else if which == 6 {
        a.w[0] = 4;
        a.s[0] = 18; // stored_opens
        a.u[0] = 1;
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    } else if (0..=5).contains(&which) {
        a.w[0] = 7;
        a.s[0] = which;
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    }
}

pub(crate) unsafe fn sift_pg_pp_env(o: *mut CPgEnvState) {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    unsafe {
        *o = CPgEnvState {
            inval: a.u[0],
            cid: a.w[0],
            dbid: a.w[1],
            preagg_am: a.w[2],
            gran_rows: a.w[3],
            point_max_vals: a.w[4],
            work_mem_bytes: a.u[1] as usize,
            enable_scan: a.b[0],
            agg_force: a.b[1],
            arms_noted: a.b[2],
            serializable: a.b[3],
            in_recovery: a.b[4],
        };
    }
}

pub(crate) unsafe fn sift_pg_pp_mcxt_op(
    op: c_int,
    cx: *mut c_void,
    name: *const c_char,
    sz: usize,
    align: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if op == 0 {
        let mut a = F2AggLeafArgs::ws(1, 0).ps([cx]);
        unsafe { call_a(A_MCXT_QUERY, &mut a, err) };
        return a.p[0];
    }
    if op == 3 {
        let mut a = F2AggLeafArgs::ws(1, 0).ps([cx, name.cast_mut().cast()]);
        if unsafe { call_a(A_MCXT_CREATE, &mut a, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        return a.p[0];
    }
    unsafe { pg_mcxt_alloc(ptr::null_mut(), sz, align, false, err) }
}

pub(crate) unsafe fn sift_pg_pp_list_bms(
    op: c_int,
    a_ptr: *mut c_void,
    b: c_int,
    c: u64,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut a = F2AggLeafArgs::default();
    match op {
        8 => {
            a.p[0] = a_ptr;
            unsafe { call_a(A_STR_NODE, &mut a, err) };
            a.p[0] as usize as u64
        }
        9 => {
            a = F2AggLeafArgs::default().ws_arr([6, c as u32]).ps([a_ptr]);
            if unsafe { call_a(A_LIST_OP, &mut a, err) } != SiftStatus::Ok {
                return a_ptr as usize as u64;
            }
            a.p[0] as usize as u64
        }
        10 | 11 => {
            let w0 = if op == 10 { 4 } else { 2 };
            unsafe {
                F2AggLeafArgs::ws(w0, 0)
                    .ps([a_ptr])
                    .ptr_a::<c_void>(A_STR_NODE, err) as usize as u64
            }
        }
        12 => {
            a = F2AggLeafArgs::ws(0, 55)
                .ws_arr([0, b as u32])
                .ps([a_ptr, c as usize as *mut c_void]);
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok {
                return a_ptr as usize as u64;
            }
            a.p[0] as usize as u64
        }
        _ => {
            a = F2AggLeafArgs::ws(0, 56).ws_arr([0, b as u32]).ps([a_ptr]);
            unsafe { call_b(107, &mut a, err) };
            u64::from(a.b[0])
        }
    }
}

pub(crate) unsafe fn sift_pg_pp_rel_info(
    rel: *mut c_void,
    read_nblocks: bool,
    o: *mut CPgRelInfo,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(o, 0, 1) };
    if rel.is_null() {
        return;
    }
    let mut r0 = F2AggLeafArgs::default().ps([rel]).bs_arr([read_nblocks]);
    if unsafe { call_a(A_REL_META, &mut r0, err) } != SiftStatus::Ok {
        return;
    }
    let mut r1 = F2AggLeafArgs::ws(1, 0).ps([rel]);
    if unsafe { call_a(A_REL_META, &mut r1, err) } != SiftStatus::Ok {
        return;
    }
    unsafe {
        *o = CPgRelInfo {
            oid: r0.w[0],
            am: r0.w[1],
            indrelid: r0.w[2],
            relkind: r0.s[1] as u8,
            is_index: r0.b[1],
            indisvalid: r0.b[2],
            indisready: r0.b[3],
            has_pred: r1.b[0],
            has_list_lookup: r1.b[1],
            has_unnest: r1.b[2],
            natts: r0.s[0],
            nblocks: r0.u[0] as u32,
            relname: r0.p[2].cast(),
            unnest_opt: r1.p[2].cast(),
            indpred: r1.p[1],
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_rel_op(
    op: c_int,
    oid: u32,
    rel: *mut c_void,
    arg: c_int,
    s0: *const c_char,
    s1: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    match op {
        0..=2 => {
            a = F2AggLeafArgs::default()
                .ws_arr([if op == 2 { 5 } else { op as u32 }, oid])
                .ss_arr([arg]);
            if unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        3 => {
            a = F2AggLeafArgs::ws(
                if arg >= 100 { 7 } else { 6 },
                if arg >= 100 { arg - 100 } else { arg },
            )
            .ps([rel]);
            unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) };
            ptr::null_mut()
        }
        4 => {
            a.w[0] = 10;
            a.p[0] = rel;
            if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let mut l = F2AggLeafArgs::default().ws_arr([12, oid]).ps([a.p[0]]);
            if unsafe { call_a(A_LIST_OP, &mut l, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            l.p[0]
        }
        5 | 6 => {
            let (st, r) = unsafe {
                F2AggLeafArgs::default()
                    .ws_arr([if op == 5 { 5 } else { 4 }, oid])
                    .run_a(A_REL_META, err)
            };
            if st != SiftStatus::Ok {
                ptr::null_mut()
            } else if op == 5 {
                r.w[0] as usize as *mut c_void
            } else {
                r.p[0]
            }
        }
        7 => {
            a = F2AggLeafArgs::ws(2, arg).ps([rel]);
            if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.s[1] as isize as *mut c_void
        }
        8 => {
            a = F2AggLeafArgs::ws(6, 0).ps([s0.cast_mut().cast(), s1.cast_mut().cast()]);
            if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.w[0] as usize as *mut c_void
        }
        10 => {
            a.w[0] = 2;
            a.w[1] = oid;
            a.s[0] = 0; // NoLock
            if unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let b = a.p[0];
            let mut rm = F2AggLeafArgs::default().ps([b]);
            unsafe { call_a(A_REL_META, &mut rm, err) };
            let mut adv = F2AggLeafArgs::ws(0, 57).ps([b, rel]);
            let st = unsafe { call_b(107, &mut adv, err) };
            let mut cl = F2AggLeafArgs::ws(8, 0).ps([b]);
            unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *s0.cast_mut().cast::<*mut c_void>() = adv.p[0];
                    *s1.cast_mut().cast::<u32>() = if rm.b[1] { rm.w[2] } else { oid };
                }
            }
            ptr::null_mut()
        }
        _ => {
            a.p[0] = rel;
            if unsafe { call_a(A_STORE_META, &mut a, err) } == SiftStatus::Ok {
                unsafe {
                    let p = s0.cast_mut().cast::<*const c_void>();
                    let iv = s1.cast_mut().cast::<c_int>();
                    *p = a.p[1];
                    *p.add(1) = a.p[2];
                    *p.add(2) = a.p[5];
                    *iv = a.s[1];
                    *iv.add(1) = i32::from(a.b[2]);
                }
            }
            ptr::null_mut()
        }
    }
}

pub(crate) unsafe fn sift_pg_pp_node_view(
    n: *const c_void,
    strip_relabel: bool,
    o: *mut CPgNodeView,
) {
    unsafe { ptr::write_bytes(o, 0, 1) };
    let a = unsafe {
        F2AggLeafArgs::default()
            .ps([n.cast_mut()])
            .bs_arr([strip_relabel])
            .qa(A_NODE_UNPACK)
    };
    let ov = unsafe { &mut *o };
    let (k, fl, opno, coll, sub, args, inner): (
        u8,
        bool,
        u32,
        u32,
        c_int,
        *const c_void,
        *const c_void,
    ) = match a.s[0] {
        3 => (1, false, a.w[0], a.w[2], 0, a.p[1], ptr::null()),
        7 => (2, a.b[0], a.w[0], a.w[1], 0, a.p[1], ptr::null()),
        5 => (3, a.b[0], 0, 0, a.s[1], ptr::null(), a.p[1]),
        6 => {
            let is_not = a.s[1] == NOT_EXPR;
            (
                if is_not { 8 } else { 4 },
                false,
                0,
                0,
                a.s[1],
                a.p[1],
                if is_not { a.p[2] } else { ptr::null() },
            )
        }
        1 | 2 | 9 => {
            ov.typid = a.w[0];
            if a.s[0] == 1 {
                (ov.kind, ov.varno, ov.subkind, ov.varlevelsup) = (5, a.s[1], a.s[2], a.s[3]);
            } else if a.s[0] == 2 {
                (ov.kind, ov.flag, ov.constval) = (6, a.b[0], a.u[0]);
            } else {
                (ov.kind, ov.flag, ov.subkind) = (7, a.s[1] == 0 || a.s[1] == 1, a.s[1]);
            }
            return;
        }
        _ => return,
    };
    ov.kind = k;
    ov.flag = fl;
    ov.opno = opno;
    ov.collid = coll;
    ov.subkind = sub;
    ov.args = args;
    ov.inner = inner;
}

#[repr(C)]
struct CSiftPreaggDictPred {
    node: *const c_void,
    attno: i16,
    typid: u32,
    typmod: i32,
    collid: u32,
    leaf: c_int,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_expr_leaf(
    op: c_int,
    a0: u32,
    b0: u32,
    val: u64,
    lim: u32,
    out0: *mut c_void,
    out1: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            a.w[0] = 8;
            a.w[1] = a0;
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<u32>() = a.w[0] };
            true
        }
        1 | 3 => {
            a = F2AggLeafArgs::default().ws_arr([7, b0]).bs_arr([op == 1]);
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok || a.w[0] == 0 {
                unsafe { *out1 = 0 };
                return false;
            }
            let fam = a.w[0];
            let mut st_a = F2AggLeafArgs::default()
                .ws_arr([10, fam, a0])
                .bs_arr([false, op == 1 || lim == 0]);
            if op == 3 && lim == 0 {
                // Only private strategy
                let mut pr = F2AggLeafArgs::default()
                    .ws_arr([10, fam, a0])
                    .bs_arr([false, true, true]);
                if unsafe { call_a(A_TYPE_OP, &mut pr, err) } != SiftStatus::Ok {
                    return false;
                }
                unsafe { *out1 = pr.s[0] };
                return true;
            }
            if unsafe { call_a(A_TYPE_OP, &mut st_a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out1 = st_a.s[0] };
            true
        }
        2 => unsafe {
            sift_r3_pred_key_value_try(a0, -1, val as usize, out0.cast(), err) == SiftStatus::Ok
        },
        4 => {
            a.w[0] = 1;
            a.w[1] = a0;
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<u32>() = a.w[0] };
            true
        }
        5 => {
            if lim > 0 {
                let mut ni = F2AggLeafArgs::ws(3, 0).us_arr([val]);
                if unsafe { call_a(A_ARRAY_OP, &mut ni, err) } != SiftStatus::Ok
                    || ni.s[0] > (lim as c_int)
                    || ni.b[0]
                {
                    return false;
                }
            }
            let mut da = F2AggLeafArgs::default().ws_arr([1, a0]).us_arr([val]);
            if unsafe { call_a(A_ARRAY_OP, &mut da, err) } != SiftStatus::Ok {
                return false;
            }
            let els: *const usize = da.p[0].cast();
            let nls: *const bool = da.p[1].cast();
            let n = da.s[0];
            let vs: *mut SiftColValue = unsafe {
                pg_mcxt_alloc(
                    ptr::null_mut(),
                    (n.max(1) as usize) * size_of::<SiftColValue>(),
                    0,
                    true,
                    err,
                )
            }
            .cast();
            if vs.is_null() {
                unsafe {
                    pg_pfree(da.p[0]);
                    pg_pfree(da.p[1]);
                }
                return false;
            }
            let is_text = unsafe { sift_agg_class(a0) } == SAGG_C_TEXT as c_int;
            let mut nv = 0i32;
            for i in 0..n as usize {
                if unsafe { !*nls.add(i) } {
                    let dst = unsafe { vs.add(nv as usize) };
                    if unsafe { sift_r3_pred_key_value_try(a0, -1, *els.add(i), dst, err) }
                        != SiftStatus::Ok
                    {
                        unsafe {
                            pg_pfree(da.p[0]);
                            pg_pfree(da.p[1]);
                        }
                        return false;
                    }
                    let vr = unsafe { &mut *dst };
                    if is_text && vr.len > 0 {
                        let cp = unsafe {
                            pg_mcxt_alloc(ptr::null_mut(), vr.len as usize, 0, false, err)
                        };
                        if cp.is_null() {
                            unsafe {
                                pg_pfree(da.p[0]);
                                pg_pfree(da.p[1]);
                            }
                            return false;
                        }
                        unsafe {
                            ptr::copy_nonoverlapping(
                                vr.v.s.cast::<u8>(),
                                cp.cast::<u8>(),
                                vr.len as usize,
                            );
                            vr.v.s = cp.cast();
                        }
                    }
                    nv += 1;
                }
            }
            unsafe {
                pg_pfree(da.p[0]);
                pg_pfree(da.p[1]);
                *out0.cast::<*mut SiftColValue>() = vs;
                *out1 = nv;
            }
            true
        }
        6 => {
            a.s[0] = 58;
            a.p[0] = out0;
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok || a.p[0].is_null() {
                return false;
            }
            let mut vu = F2AggLeafArgs::default().ps([a.p[0]]);
            unsafe { call_a(A_NODE_UNPACK, &mut vu, err) };
            unsafe {
                *out1.cast::<CSiftPreaggDictPred>() = CSiftPreaggDictPred {
                    node: out0,
                    attno: vu.s[2] as i16,
                    typid: vu.w[0],
                    typmod: -1,
                    collid: vu.w[1],
                    leaf: -1,
                };
            }
            true
        }
        7 => {
            let (st, r) = unsafe { F2AggLeafArgs::ws(0, 59).ps([out0]).run_b(107, err) };
            if st == SiftStatus::Ok {
                unsafe { *out1 = r.s[1] };
            }
            st == SiftStatus::Ok
        }
        8 => {
            let node: *mut c_void =
                unsafe { F2AggLeafArgs::ws(4, 0).ps([out0]).ptr_a(A_STR_NODE, err) };
            if node.is_null() {
                return false;
            }
            let (_, nu) = unsafe {
                F2AggLeafArgs::default()
                    .ps([node])
                    .run_a(A_NODE_UNPACK, err)
            };
            let sa = nu.s[0] == 7;
            let rhs = nu.p[3];
            let mut ru = F2AggLeafArgs::default().ps([rhs]).bs_arr([true]);
            unsafe { call_a(A_NODE_UNPACK, &mut ru, err) };
            let ptype = ru.w[0];
            let pcoll = ru.w[1];
            let ptypmod = ru.s[3];
            let mut ph_ok = false;
            let (ph_st, ph_val) = unsafe {
                crate::f2e_f2agg_ffi::leaf_bridge::pg_placeholder_datum(
                    ptype, true, &mut ph_ok, err,
                )
            };
            if ph_st != SiftStatus::Ok || !ph_ok {
                return false;
            }
            let mut ph = F2AggLeafArgs::default().us_arr([ph_val]);
            let mut ti = F2AggLeafArgs::default().ws_arr([4, ptype]);
            if unsafe { call_a(A_TYPE_OP, &mut ti, err) } != SiftStatus::Ok {
                return false;
            }
            let mut mc = F2AggLeafArgs::default()
                .ws_arr([9, ptype, pcoll])
                .ss_arr([if sa { -1 } else { ptypmod }, ti.s[0]])
                .us_arr([ph.u[0]])
                .bs_arr([false, ti.b[0]]);
            if unsafe { call_a(A_STR_NODE, &mut mc, err) } != SiftStatus::Ok {
                return false;
            }
            let mut raw_u = F2AggLeafArgs::default().ps([rhs]);
            unsafe { call_a(A_NODE_UNPACK, &mut raw_u, err) };
            let replacement = if raw_u.s[0] != 9 {
                let mut rl = F2AggLeafArgs::ws(11, 0).ps([mc.p[0], rhs]);
                if unsafe { call_a(A_STR_NODE, &mut rl, err) } != SiftStatus::Ok {
                    return false;
                }
                rl.p[0]
            } else {
                mc.p[0]
            };
            // Replace `lsecond(ca)` in-place: `List.elements[1].ptr_value` (PG List: tag:4,len:4,max:4,pad:4,elements:ptr).
            unsafe {
                let elems = *nu.p[1].cast::<u8>().add(16).cast::<*mut *mut c_void>();
                *elems.add(1) = replacement;
                *out1.cast::<*mut c_void>() = node;
            }
            true
        }
        _ => {
            a = F2AggLeafArgs::default()
                .bs_arr([lim != 0])
                .ps([out0, out1.cast()]);
            unsafe { call_a(A_EXPR_PRED, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
    }
}
