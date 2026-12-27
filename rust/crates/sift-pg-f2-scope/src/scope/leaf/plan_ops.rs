//! Rust leaf wrappers & migrated orchestration for `f2_agg_pg_scope_ext.c`.

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::pg::INT4OID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};
use crate::host::call_a;
use crate::host::call_c;
use crate::host::pg_mcxt_alloc;
use crate::host::pg_mcxt_current;
use crate::host::pg_mcxt_switch;
use crate::host::sift_host_pg_mcxt_delete;
use crate::shared::A_MCXT_CREATE;
use crate::shared::A_MEM_TRACKER;
use crate::shared::A_REL_META;
use crate::shared::A_REL_OPEN_CLOSE;
use crate::shared::A_STORE_META;
use crate::shared::F2AggLeafArgs;

use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::shared::SIFT_MEM_GEN_BLOCK;

pub(crate) unsafe fn f2s_pg_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { pg_mcxt_switch(cx.cast()) }.cast()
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
            crate::try_status!(unsafe { call_a(A_STORE_META, &mut a, err) });
            let sc = unsafe { &*a.p[1].cast::<crate::shared::SiftColSchema>() };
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
    crate::try_status!(unsafe { call_c(201, &mut w, err) });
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
    let _ = unsafe { crate::host::lc(201, 2, 12, &[desc], err) };
    let (st, sl) = unsafe { crate::host::lc(200, 9, 15, &[desc], err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut m = F2AggLeafArgs::default().ps([css]);
    unsafe { call_c(201, &mut m, err) };
    let ps = m.p[6];
    let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
    let mut ec = F2AggLeafArgs::ws(2, 14).ps([estate]);
    crate::try_status!(unsafe { call_c(201, &mut ec, err) });
    let mut se = F2AggLeafArgs::ws(9, 21).ps([ec.p[0], sl.p[0]]);
    unsafe { call_c(200, &mut se, err) };
    let mut ie = F2AggLeafArgs::ws(2, 4).ps([de, ps]);
    crate::try_status!(unsafe { call_c(201, &mut ie, err) });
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

use crate::f2::scope::store::impact_members::CSiftF2MemberRow;

use crate::f2::scope::store::impact_members::CSiftF2MemberRead;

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
        crate::try_status!(unsafe { call_c(201, &mut sn, err) });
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
                    let _cl = unsafe {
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
                let _tc = unsafe { F2AggLeafArgs::ws(6, 0).ps([heap]).qa(A_REL_OPEN_CLOSE) };
            }
        }
    }
    if snap.is_null() && !use_snap.is_null() {
        let _ur = unsafe { crate::host::qc(201, 5, 12, &[use_snap]) };
    }
    st
}
