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

pub(crate) unsafe fn sift_pg_pp_pred_ctx_op(
    op: c_int,
    heap: *mut c_void,
    indpred: *mut c_void,
    pred: *mut CSiftDerivedPredicate,
    base: *const CSiftDerivedBase,
    cells: *const c_void,
    atts: *const c_int,
    leaves: *const c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(2, op);
    if op == 0 {
        a.p[0] = heap;
        a.p[1] = indpred;
        a.p[2] = pred.cast();
        return unsafe { call_b(107, &mut a, err) == SiftStatus::Ok };
    }
    a.s[1] = n;
    a.p[0] = pred.cast();
    a.p[1] = base.cast_mut().cast();
    a.p[2] = cells.cast_mut();
    a.p[3] = atts.cast_mut().cast();
    a.p[4] = leaves.cast_mut().cast();
    unsafe { call_b(107, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_pp_collect_query_rels(
    q: *const c_void,
    state: *mut c_void,
    level: usize,
    record_covered: bool,
    mark_cov: unsafe extern "C" fn(*mut c_void, usize, c_int),
    add_rel: unsafe extern "C" fn(*mut c_void, usize, u32),
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::ws(2, 2)
        .us_arr([level as u64])
        .bs_arr([record_covered])
        .ps([
            q.cast_mut(),
            state,
            mark_cov as usize as *mut c_void,
            add_rel as usize as *mut c_void,
        ]);
    unsafe { call_b(107, &mut a, err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_call_c(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            a = F2AggLeafArgs::ws(6, 3).ps([a0, b0, c0]);
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        2 => {
            a = F2AggLeafArgs::ws(3, u0 as c_int).us_arr([u1]);
            unsafe { call_a(A_STAT_PHASE, &mut a, err) == SiftStatus::Ok }
        }
        10 => {
            a = F2AggLeafArgs::ws(3, 3).ps([a0, b0, c0]);
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        15 => {
            a.w[0] = 3;
            a.p[0] = a0;
            if unsafe { call_a(A_STORE_META, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<*mut c_void>() = a.p[0] };
            true
        }
        19 => {
            a = F2AggLeafArgs::ws(0, 5).ps([a0, b0]);
            unsafe { crate::f2e_f2agg_ffi::leaf_bridge::call_c(202, &mut a, err) == SiftStatus::Ok }
        }
        21 => {
            a = F2AggLeafArgs::ws(2, 0).ps([a0, b0, c0]);
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok }
        }
        23 => {
            let p = if u0 != 0 {
                a.w[0] = 2;
                a.s[0] = 8;
                a.p[0] = a0;
                if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            } else {
                a.w[0] = 16;
                a.p[0] = a0;
                a.p[1] = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::pg_mcxt_current() }.cast();
                if unsafe { call_b(101, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            };
            let out_p = if u1 != 0 && !p.is_null() {
                let mut sv = F2AggLeafArgs::ws(16, 1).ps([
                    a0,
                    b0,
                    p,
                    unsafe { crate::f2e_f2agg_ffi::leaf_bridge::pg_mcxt_current() }.cast(),
                ]);
                if unsafe { call_b(101, &mut sv, err) } != SiftStatus::Ok {
                    return false;
                }
                sv.p[0]
            } else {
                p
            };
            unsafe { *c0.cast::<*const c_void>() = out_p };
            true
        }
        25 => {
            let mut ok = false;
            let st = unsafe {
                crate::f2e_f2agg_ffi::map_contract_ffi::plan::sift_rs_map_preagg_plan_match(
                    a0.cast(),
                    b0,
                    c0.cast(),
                    d0.cast(),
                    u0 as usize as *mut c_int,
                    u1 as usize as *mut _,
                    &mut ok,
                    err,
                )
            };
            st == SiftStatus::Ok && ok
        }
        26 => {
            let (st, r) = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::lb(104, 2, 4, &[a0], err) };
            if st == SiftStatus::Ok {
                unsafe { *b0.cast::<*mut c_void>() = r.p[1] };
            }
            st == SiftStatus::Ok && r.b[0]
        }
        28 => {
            let (st, r) =
                unsafe { crate::f2e_f2agg_ffi::leaf_bridge::lc(202, 0, 5, &[a0, d0, b0], err) };
            if st == SiftStatus::Ok {
                unsafe { *c0.cast::<bool>() = r.b[0] };
            }
            st == SiftStatus::Ok
        }
        29 => {
            a = F2AggLeafArgs::default().ws_arr([8, u0 as u32]).ps([a0, b0]);
            if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *c0.cast::<*mut c_void>() = a.p[0];
                *d0.cast::<*const c_void>() = a.p[1];
                *(u1 as usize as *mut *const c_void) = a.p[2];
            }
            true
        }
        34 => {
            a = F2AggLeafArgs::ws(18, 4).ps([a0]);
            unsafe { call_b(102, &mut a, err) == SiftStatus::Ok }
        }
        41 => {
            a = F2AggLeafArgs::ws(2, 1).ps([ptr::null_mut(), a0]);
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        44 if u0 == 0 || u0 == 1 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5, u1 as u32])
                .ss_arr([if u0 == 0 { 12 } else { 11 }, (u1 >> 32) as c_int])
                .ps([a0, b0]);
            if u0 == 0 {
                a.p[2] = c0;
                a.p[3] = d0;
            } else {
                a.p[2] = d0;
            }
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok }
        }
        49 => {
            a = F2AggLeafArgs::default()
                .ws_arr([5, unsafe { *b0.cast::<u32>() }])
                .ss_arr([25])
                .ps([a0]);
            if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<u32>() = a.w[0] };
            true
        }
        55 => {
            a.p[0] = a0;
            if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<*const c_void>() = a.p[1] };
            true
        }
        _ => {
            a = F2AggLeafArgs::ws(0, op)
                .ps([a0, b0, c0, d0])
                .us_arr([u0, u1]);
            if op == 14 {
                a.p[3] = unsafe { *d0.cast::<*mut c_void>() };
            }
            if op == 25 {
                a.p[4] = u1 as usize as *mut c_void;
            }
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            match op {
                4 => unsafe { *b0.cast::<*const c_void>() = a.p[0] },
                8 | 9 => unsafe { *c0.cast::<*mut c_void>() = a.p[0] },
                12 | 14 | 20 | 47 => unsafe { *d0.cast::<*const c_void>() = a.p[0] },
                24 | 25 => unsafe { *(u0 as usize as *mut c_int) = a.s[1] },
                31 => unsafe { *d0.cast::<*const c_void>() = a.p[4] },
                33 => unsafe { *b0.cast::<*const c_void>() = a.p[0] },
                35 => unsafe { *a0.cast::<*mut c_void>() = a.p[0] },
                36 => unsafe { *(u0 as usize as *mut c_int) = a.s[1] },
                50 => unsafe { *b0.cast::<u32>() = a.w[0] },
                _ => {}
            }
            match op {
                1 | 16 | 24 | 25 | 31 | 43 | 52 => a.b[0],
                _ => true,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_plan_op(
    op: c_int,
    root: *mut c_void,
    rel: *mut c_void,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: f64,
    d1: f64,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            a = F2AggLeafArgs::ws(1, 0).ps([root, rel]);
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok {
                return;
            }
            unsafe {
                *a0.cast::<CPgPlanRelInfo>() = CPgPlanRelInfo {
                    glob: a.p[0],
                    glob_cx: a.p[1],
                    parent_root: a.p[2],
                    parse: a.p[3],
                    rtable_len: a.s[0],
                    heap_oid: a.w[0],
                    rows: a.f[0],
                    tuples: a.f[1],
                    all_baserels_eq: a.b[0],
                    has_pseudoconst_quals: a.b[1],
                    limit_of: a.w[1],
                    indexlist: a.p[4],
                };
            }
        }
        1 => {
            a = F2AggLeafArgs::ws(1, 1).ps([ptr::null_mut(), ptr::null_mut(), a0]);
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok {
                return;
            }
            unsafe {
                let u = b0.cast::<u32>();
                *u = a.w[0];
                *u.add(1) = a.w[1];
                *u.add(2) = a.w[2];
                if !c0.is_null() {
                    *c0.cast::<*const c_void>() = a.p[0];
                    *c0.cast::<c_int>().add(2) = a.s[0];
                }
            }
        }
        2 => {
            a = F2AggLeafArgs::default()
                .ws_arr([1, unsafe { *a0.cast::<u32>() }])
                .ss_arr([2])
                .ps([root]);
            unsafe { call_b(107, &mut a, err) };
        }
        3 | 4 => {
            a = F2AggLeafArgs::ws(1, op)
                .ps([root, rel, a0, b0, c0])
                .fs_arr([d0, d1]);
            unsafe { call_b(107, &mut a, err) };
        }
        5 => {
            a = F2AggLeafArgs::default()
                .ws_arr([1, unsafe { *a0.cast::<u32>() }])
                .ss_arr([5])
                .ps([root, rel]);
            if unsafe { call_b(107, &mut a, err) } == SiftStatus::Ok {
                unsafe { *c0.cast::<f64>() = a.f[0] };
            }
        }
        6 => {
            let ptrs = a0.cast::<*mut c_void>();
            a.w[0] = 6;
            a.s[0] = 8;
            a.p[0] = root;
            a.p[1] = rel;
            unsafe {
                a.p[2] = *ptrs;
                a.p[3] = *ptrs.add(1);
                a.p[4] = *ptrs.add(2);
            }
            if unsafe { call_b(103, &mut a, err) } == SiftStatus::Ok {
                unsafe {
                    *b0.cast::<bool>() = a.b[0];
                    let out = c0.cast::<f64>();
                    *out = a.f[0];
                    *out.add(1) = a.f[1];
                    *out.add(2) = a.f[2];
                }
            }
        }
        _ => {
            let ptrs = a0.cast::<*mut c_void>();
            let mut cs = 0.0f64;
            let mut oid = 0u32;
            unsafe {
                let _ = crate::f2e_f2agg_ffi::leaf_f2e::scan_b::sift_rs_map_month_day_pair(
                    root,
                    rel,
                    *ptrs,
                    *ptrs.add(1),
                    *ptrs.add(2),
                    *ptrs.add(3),
                    d0,
                    b0.cast(),
                    &mut cs,
                    &mut oid,
                    err,
                );
                *c0.cast::<u32>() = oid;
            }
        }
    }
}
