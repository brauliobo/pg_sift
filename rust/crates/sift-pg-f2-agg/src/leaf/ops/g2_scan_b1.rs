//! Rust leaf wrappers & migrated orchestration for `scan_fill_ffi` & `agg_source_batch` (replacing `f2_agg_pg_scan.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan_host::CF2ZoneClauseInfo;
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_NODE_UNPACK, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c,
};

use crate::consts::{F_LOWER_TEXT, NOT_EXPR, SAGG_STAGE_UNCAST_WHERE, SAGG_STAGE_WHERE};

pub(crate) unsafe fn sift_pg_scan_setup_op(
    op: c_int,
    a0: *const c_void,
    b0: *const c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    e0: *mut c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a;
    match op {
        5 => {
            a = F2AggLeafArgs::default().ws_arr([5]).ss_arr([17, n]).ps([
                a0.cast_mut(),
                b0.cast_mut(),
                c0,
            ]);
            if unsafe { call_c(201, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        7 => {
            a = F2AggLeafArgs::default()
                .ss_arr([26, n, e0 as usize as c_int])
                .ws_arr([0, d0 as usize as u32])
                .ps([a0.cast_mut(), c0]);
            unsafe { call_c(203, &mut a, err) };
            ptr::null_mut()
        }
        8 => {
            let sr = unsafe { &mut *a0.cast_mut().cast::<CAggScan>() };
            let mut inp = [0u64; 1400];
            let mut ii = F2AggLeafArgs::ws(0, 1)
                .bs_arr([!sr.is_table])
                .ps([inp.as_mut_ptr().cast(), sr.host]);
            if unsafe { call_c(202, &mut ii, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let sp = unsafe {
                &*sr.spec
                    .cast::<sift_pg_agg_exec::compat::r3_aex_ffi::agg_abi::CSiftAggSpec>()
            };
            unsafe { *e0.cast::<u8>() = SAGG_STAGE_WHERE };
            let mut b1 = F2AggLeafArgs::ws(1, 6)
                .ps([sp.vqual, inp.as_mut_ptr().cast(), c0, d0, sp.exec])
                .bs_arr([sp.vqual_ordered]);
            if unsafe { call_b(108, &mut b1, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            sr.bq = b1.p[0];
            unsafe { *e0.cast::<u8>() = SAGG_STAGE_UNCAST_WHERE };
            b1.p[0] = sp.vqual;
            b1.s[0] = 7;
            if unsafe { call_b(108, &mut b1, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            sr.bq_uncast = b1.p[0];
            ptr::null_mut()
        }
        9 => {
            a = F2AggLeafArgs::ws(1, 8).ps([a0.cast_mut()]);
            unsafe {
                let u = b0.cast::<u64>();
                a.u[0] = *u;
                a.u[1] = *u.add(1);
            }
            a.p[1] = c0;
            a.s[1] = d0 as usize as c_int;
            a.s[2] = n;
            a.p[2] = e0;
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.u[0] as usize as *mut c_void
        }
        10..=14 => {
            a = F2AggLeafArgs::ws(1, op - 1)
                .ps([a0.cast_mut(), b0.cast_mut(), c0])
                .bs_arr([n != 0]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return ptr::null_mut();
            }
            if op == 14 {
                unsafe { *d0.cast::<u64>() = a.u[0] };
            }
            1usize as *mut c_void
        }
        _ => {
            a = F2AggLeafArgs::default()
                .ws_arr([1])
                .ss_arr([if op == 6 { 5 } else { op }, n])
                .ps([a0.cast_mut(), b0.cast_mut(), c0, d0, e0]);
            if op == 1 {
                a.p[1] = c0;
            } else if op == 4 {
                a.p[1] = c0;
                a.p[2] = d0;
                a.u[0] = e0 as usize as u64;
            }
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
    }
}
pub(crate) unsafe fn sift_pg_scan_exec_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    e0: *mut c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default();
    if op == 1 {
        a.s[0] = 2;
        a.p[0] = a0;
        a.p[1] = b0;
        a.p[2] = c0;
        a.p[3] = d0;
        unsafe { call_c(203, &mut a, err) };
        return;
    }
    if op == 14 {
        a.w[0] = 5;
        a.s[0] = 18;
        a.p[0] = a0;
        unsafe { call_c(201, &mut a, err) };
        return;
    }
    a.w[0] = 1;
    a.s[0] = match op {
        0 => 14,
        2..=13 => 13 + op,
        15 => 27,
        16 => 28,
        _ => 29,
    };
    a.s[1] = n;
    a.p[0] = a0;
    a.p[1] = b0;
    a.p[2] = c0;
    a.p[3] = d0;
    a.p[4] = e0;
    if op == 16 {
        a.u[0] = c0 as usize as u64;
    }
    unsafe { call_b(108, &mut a, err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_scan_preagg_par_open(
    which: c_int,
    spec: *const c_void,
    g: *mut c_void,
    rows: *mut c_void,
    stats: *mut c_void,
    first: *const c_int,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if which == 7 {
        let mut run: sift_pg_f2_scope::scope::unnest::run::abi::CUnRun =
            unsafe { core::mem::zeroed() };
        let _ = unsafe {
            sift_pg_f2_scope::scope::unnest::run::sift_rs_agg_unnest_scan_rows(
                (&raw mut run).cast(),
                spec.cast(),
                rows.cast(),
                g,
                a0,
                heap,
                index,
                b0,
                n,
                snap,
                c0,
                stats,
                err,
            )
        };
        return ptr::null_mut();
    }
    let mut a = F2AggLeafArgs::default().ws_arr([1]).ss_arr([30 + which, n]);
    match which {
        0 => {
            a = a.ps([
                spec.cast_mut(),
                g,
                first.cast_mut().cast(),
                a0,
                b0,
                stats,
                c0,
            ]);
        }
        1 => {
            a = a.ps([a0, heap, index, snap, b0, c0, g, rows]);
        }
        5 | 6 => {
            a.p[0] = a0;
        }
        _ => {
            a = a.ps([
                if which == 4 { heap } else { spec.cast_mut() },
                g,
                rows,
                stats,
                if which == 7 {
                    heap
                } else {
                    first.cast_mut().cast()
                },
                index,
                snap,
                a0,
                b0,
                c0,
            ]);
        }
    }
    if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_scan_prefetch_open(
    s: *mut CAggScan,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    nkeys: c_int,
    plan_out: *mut *const c_void,
    scan_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut a =
        F2AggLeafArgs::default()
            .ws_arr([2])
            .ss_arr([0, nkeys])
            .ps([s.cast(), heap, index, snap]);
    if unsafe { call_b(108, &mut a, err) } == SiftStatus::Ok {
        unsafe {
            *plan_out = a.p[4];
            *scan_out = a.p[5];
        }
    }
}

unsafe fn fill_zvar(n: *const c_void, out: &mut CF2ZoneClauseInfo, idx: usize) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ps([n.cast_mut()])
            .bs_arr([true])
            .qa(A_NODE_UNPACK)
    };
    if a.s[0] == 1 {
        out.v_is[idx] = true;
        out.v_no[idx] = a.s[1] as u32;
        out.v_att[idx] = a.s[2] as i16;
        out.v_sup[idx] = a.s[3] as u32;
        out.v_ty[idx] = a.w[0];
    }
}

pub(crate) unsafe fn sift_pg_zones_unpack_clause(
    clause: *const c_void,
    out: *mut CF2ZoneClauseInfo,
    err: *mut SiftErrBuf,
) {
    unsafe { *out = CF2ZoneClauseInfo::default() };
    if clause.is_null() {
        return;
    }
    let ov = unsafe { &mut *out };
    let mut a = F2AggLeafArgs::default().ps([clause.cast_mut()]);
    unsafe { call_a(A_NODE_UNPACK, &mut a, err) };
    if a.s[0] == 3 || a.s[0] == 7 {
        let arr = a.s[0] == 7;
        if a.s[1] == 2 {
            let a0 = a.p[2];
            let a1 = a.p[3];
            ov.kind = if arr { 2 } else { 1 };
            ov.opno = a.w[0];
            ov.collid = if arr { a.w[1] } else { a.w[2] };
            ov.use_or = !arr || a.b[0];
            if !arr {
                let mut cm = F2AggLeafArgs::default().ws_arr([8, ov.opno]);
                unsafe { call_a(A_TYPE_OP, &mut cm, err) };
                ov.comm_opno = cm.w[0];
            }
            let strip = |n| unsafe {
                sift_pg_f2_storage::storage::leaf_bridge::la(A_NODE_UNPACK, 2, 0, &[n], err)
                    .1
                    .p[0]
            };
            let etype = |n| unsafe {
                sift_pg_f2_storage::storage::leaf_bridge::la(A_NODE_UNPACK, 3, 0, &[n], err)
                    .1
                    .w[0]
            };
            ov.lhs = strip(a0);
            ov.rhs = strip(a1);
            ov.lhs_type = etype(a0);
            ov.rhs_type = etype(a1);
            if arr {
                ov.rhs_elem_type = unsafe {
                    F2AggLeafArgs::default()
                        .ws_arr([1, ov.rhs_type])
                        .run_a(A_TYPE_OP, err)
                        .1
                        .w[0]
                };
            }
            unsafe {
                fill_zvar(ov.lhs, ov, 0);
                fill_zvar(ov.rhs, ov, 1);
            }
            for s in 0..if arr { 1 } else { 2 } {
                let side = if s == 0 { ov.lhs } else { ov.rhs };
                let mut fu = F2AggLeafArgs::default().ps([side.cast_mut()]);
                unsafe { call_a(A_NODE_UNPACK, &mut fu, err) };
                if fu.s[0] == 4 && fu.w[0] == F_LOWER_TEXT && fu.s[1] == 1 {
                    ov.lower_side = s + 1;
                    ov.lower_collid = fu.w[1];
                    unsafe { fill_zvar(fu.p[2], ov, 0) };
                    break;
                }
            }
        }
    } else if a.s[0] == 5 && !a.b[0] {
        ov.kind = 3;
        ov.is_not_null = a.s[1] == 1;
        unsafe { fill_zvar(a.p[1], ov, 0) };
    } else if a.s[0] == 6 && a.s[1] == NOT_EXPR && a.s[2] == 1 {
        ov.kind = 4;
        unsafe { fill_zvar(a.p[2], ov, 0) };
    } else {
        unsafe { fill_zvar(clause, ov, 0) };
        if ov.v_is[0] {
            ov.kind = 5;
        }
    }
}
