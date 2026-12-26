//! Rust leaf wrappers & migrated orchestration for `scan_fill_ffi` & `agg_source_batch` (replacing `f2_agg_pg_scan.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftStrView;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ARRAY_OP, A_BMS_OP, A_COLL_OP, A_DATUM_OP, A_ENV_GLOBALS, A_ERR_OP, A_FUNC_TZ_OP, A_LIST_OP,
    A_MCXT_CREATE, A_MCXT_QUERY, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE, A_STAT_PHASE,
    A_STORE_META, A_STR_NODE, A_SYSCACHE_OP, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c,
    pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_mem_allocated,
    pg_mcxt_switch,
};
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{CF2ScanRelMeta, CF2ZoneClauseInfo};
use crate::f2e_f2agg_ffi::scan_fill_ffi::{CAggCol, CAggMember, CAggScan};

use crate::f2::agg::consts::F_JSONB_ARRAY_LENGTH;
use crate::f2::agg::consts::F_LOWER_TEXT;
use crate::f2::agg::consts::NOT_EXPR;
use crate::f2::agg::consts::SAGG_JX_VALUE;
use crate::f2::agg::consts::SAGG_STAGE_UNCAST_WHERE;
use crate::f2::agg::consts::SAGG_STAGE_WHERE;

pub(crate) unsafe fn sift_pg_zones_eval_op(
    op: c_int,
    a0: *const c_void,
    b0: *const c_void,
    c0: *const c_void,
    o0: u32,
    o1: u32,
    i0: c_int,
    d0: u64,
    out0: *mut c_void,
    out1: *mut c_void,
    out2: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            a = F2AggLeafArgs::ws(2, 6).ps([a0.cast_mut(), b0.cast_mut()]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return false;
            }
            unsafe {
                *out0.cast::<usize>() = a.u[0] as usize;
                *out1.cast::<bool>() = a.b[1];
            }
            true
        }
        1 => {
            a = F2AggLeafArgs::default()
                .ws_arr([11, o0, o1])
                .bs_arr([false, i0 != 0]);
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return false;
            }
            unsafe {
                *out0.cast::<c_int>() = a.s[0];
                *out1.cast::<u32>() = a.w[0];
                *out2.cast::<u32>() = a.w[1];
            }
            true
        }
        2 => {
            a.u[0] = d0;
            if unsafe { call_a(A_ARRAY_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *out0.cast::<*mut c_void>() = a.p[0];
                *out1.cast::<*mut c_void>() = a.p[1];
                *out2.cast::<c_int>() = a.s[0];
                *c0.cast_mut().cast::<u32>() = a.w[0];
            }
            true
        }
        3 => {
            a = F2AggLeafArgs::ws(4, 0)
                .us_arr([d0])
                .bs_arr([!out2.is_null()]);
            if unsafe { call_a(A_DATUM_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *out0.cast::<*const c_char>() = a.p[0].cast();
                *out1.cast::<u32>() = a.w[0];
                if !out2.is_null() {
                    *out2.cast::<bool>() = a.b[1];
                }
            }
            true
        }
        4 => {
            a.w[0] = 5;
            a.w[1] = o0;
            unsafe { call_a(A_COLL_OP, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        5 => {
            a = F2AggLeafArgs::default()
                .ws_arr([2, o0, o1])
                .ss_arr([1, i0, i32::from(unsafe { *out1.cast::<i16>() }), unsafe {
                    *out2.cast::<c_int>()
                }])
                .us_arr([d0])
                .ps([a0.cast_mut(), b0.cast_mut(), c0.cast_mut(), out0]);
            unsafe { call_b(108, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        6 => {
            let mut rm = F2AggLeafArgs::default().ps([a0.cast_mut()]);
            if unsafe { call_a(A_REL_META, &mut rm, err) } != SiftStatus::Ok {
                return false;
            }
            let tbl = rm.s[1] as u8 != b'i';
            let mut ii = F2AggLeafArgs::ws(0, 1)
                .bs_arr([!tbl])
                .ps([out0, a0.cast_mut()]);
            if unsafe { call_c(202, &mut ii, err) } != SiftStatus::Ok {
                return false;
            }
            let es = if !b0.is_null() {
                let sp = unsafe { &*b0.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggSpec>() };
                if !sp.exec.is_null() {
                    let ps = unsafe { *sp.exec.cast::<*mut c_void>() };
                    if !ps.is_null() {
                        // PlanState.state is at offset 16 (NodeTag:4,pad:4,plan:8,state:8).
                        unsafe { *ps.cast::<*mut c_void>().add(2) }
                    } else {
                        ptr::null_mut()
                    }
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
            if !es.is_null() {
                let mut ib = F2AggLeafArgs::ws(2, 30).ps([out0, es]);
                if unsafe { call_b(108, &mut ib, err) } != SiftStatus::Ok {
                    return false;
                }
            }
            if !out1.is_null() {
                unsafe { *out1.cast::<*mut c_void>() = es };
            }
            if !out2.is_null() {
                let pli = if !es.is_null() {
                    let mut ei = F2AggLeafArgs::ws(2, 22).ps([es]);
                    unsafe { call_b(108, &mut ei, err) };
                    ei.p[2]
                } else {
                    ptr::null_mut()
                };
                unsafe { *out2.cast::<*mut c_void>() = pli };
            }
            tbl
        }
        7 => {
            let mut sm = F2AggLeafArgs::default()
                .ps([a0.cast_mut()])
                .bs_arr([false, true]);
            if unsafe { call_a(A_STORE_META, &mut sm, err) } != SiftStatus::Ok {
                return false;
            }
            // Wait: `op == 7` returns `const SiftColRel *` in `*out0`! Need `sift_col_rel_private` directly?
            // Let's check: `leaf_a` op 22 returns schema/first/f2rel, NOT `cr`! We can put `cr` in `p[6]` of op 22!
            unsafe { *out0.cast::<*const c_void>() = sm.p[6] };
            true
        }
        8 => {
            a = F2AggLeafArgs::default()
                .ws_arr([13, o0])
                .ss_arr([i0 + 1])
                .ps([a0.cast_mut()]);
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<c_int>() = a.s[1] };
            true
        }
        9 => {
            let mut io = F2AggLeafArgs::ws(4, 0).ps([b0.cast_mut()]);
            unsafe { call_a(A_NODE_UNPACK, &mut io, err) };
            unsafe { *out0.cast::<bool>() = io.b[0] };
            if io.b[0] {
                unsafe { *out1.cast::<*mut c_void>() = io.p[0] };
                return true;
            }
            let mut oc = F2AggLeafArgs::ws(2, 2).ps([b0.cast_mut()]);
            if unsafe { call_b(108, &mut oc, err) } != SiftStatus::Ok || !oc.b[0] {
                return false;
            }
            unsafe {
                *out1.cast::<*mut c_void>() = oc.p[1];
                *out2.cast::<c_int>() = oc.s[1];
                let os = c0.cast_mut().cast::<u32>();
                *os = oc.w[0];
                *os.add(1) = oc.w[1];
                *os.add(2) = oc.w[2];
            }
            true
        }
        _ => {
            a = F2AggLeafArgs::ws(2, 4).ps([
                a0.cast_mut(),
                b0.cast_mut(),
                c0.cast_mut(),
                out1,
                out2,
                d0 as *mut c_void,
            ]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<c_int>() = a.s[1] };
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_zones_or_and_ranges(
    host: *mut c_void,
    store: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    estate: *mut c_void,
    params: *mut c_void,
    in_p: *mut c_void,
    clause: *const c_void,
    z_out: *mut c_void,
    set_out: *mut c_void,
    has_or_out: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { *has_or_out = false };
    let mut io = F2AggLeafArgs::ws(4, 0).ps([clause.cast_mut()]);
    unsafe { call_a(A_NODE_UNPACK, &mut io, err) };
    if io.b[0] {
        let mut has_or = false;
        let st = unsafe {
            crate::r3_f2su_ffi::unnest_where::sift_rs_agg_or_zone_test(
                host,
                store,
                schema.cast(),
                first,
                estate,
                clause,
                z_out.cast(),
                &mut has_or,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return false;
        }
        unsafe { *has_or_out = has_or };
    }
    let mut ro = F2AggLeafArgs::ws(2, 3).ps([clause.cast_mut(), params, in_p, set_out]);
    unsafe { call_b(108, &mut ro, err) == SiftStatus::Ok && ro.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_card_op(
    op: c_int,
    rel: *mut c_void,
    a0: *mut c_void,
    b0: *mut c_void,
    u0: u32,
    c0: *mut c_void,
    d0: *mut c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            a = F2AggLeafArgs::ws(2, 7).ps([rel, a0, b0]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        1 => {
            let mut lg = F2AggLeafArgs::default().ws_arr([12, u0]).ps([rel, a0, b0]);
            if unsafe { call_b(102, &mut lg, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let hdr = lg.p[1];
            let cols: *const u16 = c0.cast();
            let out: *mut bool = d0.cast();
            for i in 0..n as usize {
                let mut ov = F2AggLeafArgs::default()
                    .ws_arr([2])
                    .ss_arr([1, i32::from(unsafe { *cols.add(i) })])
                    .ps([hdr]);
                unsafe { call_b(105, &mut ov, err) };
                unsafe { *out.add(i) = ov.b[0] };
            }
            1usize as *mut c_void
        }
        2 => {
            if u0 != 0 {
                a.w[0] = 2;
                a.s[0] = 8;
                a.p[0] = rel;
                if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.p[0]
            } else {
                a.w[0] = 16;
                a.p[0] = rel;
                a.p[1] = a0;
                if unsafe { call_b(101, &mut a, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.p[0]
            }
        }
        3 => {
            a = F2AggLeafArgs::ws(2, 9).ps([rel, a0, b0]);
            if unsafe { call_b(108, &mut a, err) } == SiftStatus::Ok && a.b[0] {
                1usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        }
        4 => {
            if unsafe {
                F2AggLeafArgs::default()
                    .ws_arr([2, u0])
                    .ss_arr([10])
                    .ps([a0])
                    .ok_b(108, err)
            } {
                1usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        }
        5 => unsafe { F2AggLeafArgs::ws(2, 11).ps([a0]).ptr_b(108, err) },
        6 => {
            a = F2AggLeafArgs::default()
                .ws_arr([2, u0])
                .ss_arr([12, n])
                .ps([a0, b0, c0, d0]);
            unsafe { call_b(108, &mut a, err) };
            ptr::null_mut()
        }
        7 => {
            a.w[0] = 4;
            a.p[1] = a0;
            if unsafe { call_a(A_MCXT_CREATE, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        8 => {
            a = F2AggLeafArgs::ws(2, 13).ps([a0, c0]);
            unsafe { call_b(108, &mut a, err) };
            ptr::null_mut()
        }
        _ => {
            unsafe { call_a(A_ENV_GLOBALS, &mut a, err) };
            unsafe {
                *a0.cast::<u64>() = a.u[0];
                *b0.cast::<u32>() = a.w[0];
                *c0.cast::<u64>() = a.u[4];
            }
            ptr::null_mut()
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_src_store_op(
    op: c_int,
    a0: *mut c_void,
    flag: bool,
    b0: *mut c_void,
    g: u32,
    n: u32,
    sink: *const c_void,
    sink_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    match op {
        0..=5 => {
            a = F2AggLeafArgs::default()
                .ws_arr([2, g, n])
                .ss_arr([14 + op])
                .bs_arr([flag])
                .ps([a0, b0, sink.cast_mut(), sink_arg]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if op == 2 {
                usize::from(a.b[0]) as *mut c_void
            } else {
                a.p[0]
            }
        }
        6 => {
            a = F2AggLeafArgs::ws(9, 14).ps([a0]);
            if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        7 => {
            a = F2AggLeafArgs::ws(9, 16).ps([a0]);
            unsafe { call_c(200, &mut a, err) };
            ptr::null_mut()
        }
        8 => {
            a.w[0] = 4;
            a.p[0] = a0;
            unsafe { call_a(A_ERR_OP, &mut a, err) };
            ptr::null_mut()
        }
        9 => {
            let mut ep = F2AggLeafArgs::ws(2, 20).ps([a0, ptr::null_mut(), sink_arg]);
            if unsafe { call_b(108, &mut ep, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let mut ei = F2AggLeafArgs::ws(2, 22).ps([sink_arg]);
            unsafe { call_b(108, &mut ei, err) };
            let mut is = F2AggLeafArgs::ws(5, 17).ps([b0, a0, ei.p[1]]);
            if unsafe { call_c(201, &mut is, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let scan = is.p[0];
            let mut rs = F2AggLeafArgs::ws(1, 26).ps([scan]);
            let _ = unsafe { call_b(108, &mut rs, err) };
            let mut pp = F2AggLeafArgs::ws(0, 46).ps([scan, ptr::null_mut(), sink.cast_mut()]);
            let _ = unsafe { call_c(203, &mut pp, err) };
            let mut es = F2AggLeafArgs::ws(5, 18).ps([scan]);
            unsafe { call_c(201, &mut es, err) };
            ptr::null_mut()
        }
        10 => {
            a = F2AggLeafArgs::ws(2, 21).ps([a0, b0, sink.cast_mut(), sink_arg]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.u[0] as usize as *mut c_void
        }
        11 => {
            a = F2AggLeafArgs::ws(2, 22).ps([a0]);
            if unsafe { call_b(108, &mut a, err) } == SiftStatus::Ok {
                unsafe {
                    *b0.cast::<*mut c_void>() = a.p[0];
                    *sink_arg.cast::<*mut c_void>() = a.p[1];
                }
            }
            ptr::null_mut()
        }
        _ => {
            let args = sink.cast::<*const c_void>();
            a.w[0] = 2;
            a.s[0] = 23;
            a.u[0] = unsafe { *sink.cast::<u64>() };
            a.p[0] = a0;
            a.p[1] = b0;
            a.p[2] = sink_arg;
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return ptr::null_mut();
            }
            let atts = unsafe { (*args.add(1)).cast::<i16>() };
            let vals = unsafe { (*args.add(2)).cast_mut().cast::<usize>() };
            let nulls = unsafe { (*args.add(3)).cast_mut().cast::<bool>() };
            for i in 0..n as usize {
                let mut ga = F2AggLeafArgs::default()
                    .ws_arr([2])
                    .ss_arr([7, i32::from(unsafe { *atts.add(i) })])
                    .ps([sink_arg]);
                if unsafe { call_c(201, &mut ga, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                unsafe {
                    *vals.add(i) = ga.u[0] as usize;
                    *nulls.add(i) = ga.b[0];
                }
            }
            1usize as *mut c_void
        }
    }
}

pub(crate) unsafe fn sift_pg_topn_op(
    op: c_int,
    a0: *mut c_void,
    b0: *const c_void,
    c0: *mut c_void,
    i0: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    if op == 3 {
        // `F2AggCtx`: cx@0, index@1, heap@2, f@3, schema@4, rel@5, plan@6, snap@7
        let ptrs = a0.cast::<*mut c_void>();
        a.w[0] = 1;
        a.s[0] = i0;
        unsafe {
            a.p[0] = *ptrs.add(2);
            a.p[1] = *ptrs.add(7);
        }
        return unsafe { call_a(A_SYSCACHE_OP, &mut a, err) == SiftStatus::Ok && a.b[0] };
    }
    a.w[0] = 2;
    a.s[0] = match op {
        0 => 24,
        1 => 25,
        2 => 26,
        4 => 27,
        5 => 28,
        _ => 29,
    };
    a.s[1] = i0;
    a.p[0] = a0;
    if op == 4 {
        a.w[1] = i0 as u32;
    } else if op == 5 {
        let u = b0.cast::<u32>();
        let kb = c0.cast::<*mut c_void>();
        unsafe {
            a.w[1] = *u;
            a.w[2] = *u.add(1);
            a.w[3] = *u.add(2);
            a.p[1] = *kb;
            a.p[2] = *kb.add(1);
        }
    } else {
        a.p[1] = b0.cast_mut();
        a.p[2] = c0;
    }
    let ok = unsafe { call_b(108, &mut a, err) == SiftStatus::Ok };
    ok && matches!(op, 0 | 2 | 4) || (ok && a.b[0])
}

pub(crate) unsafe fn sift_pg_topn_phase_and_cap(which: c_int) -> u32 {
    let mut a = F2AggLeafArgs::default();
    if which == 0 || which == 4 {
        a.w[0] = 6;
        a.s[0] = which;
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
        return a.w[0];
    }
    if (1..=3).contains(&which) {
        a.s[0] = 64 + which; // 65..67 in unified phase_visit table
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    }
    0
}
