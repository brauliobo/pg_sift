//! Rust leaf wrappers & migrated orchestration for `f2_agg_pg_scope_ext.c`.

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::pg::INT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};
use crate::host::call_a;
use crate::host::call_c;
use crate::host::pg_mcxt_alloc;
use crate::host::pg_mcxt_current;
use crate::host::pg_mcxt_switch;
use crate::host::sift_host_pg_mcxt_delete;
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
    rel: *mut HostRel,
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
                a.p[0] = rel.cast();
                unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, ptr::null_mut()) };
            }
            SiftStatus::Ok
        }
        2 => {
            a.p[0] = rel.cast();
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
            a.p[0] = rel.cast();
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
                    let mut rm = leaf::primitives_pg::RelationGetDescr::new(rel.cast());
                    unsafe { rm.call(err) };
                    unsafe { *p2 = rm.arg3 };
                }
            }
            SiftStatus::Ok
        }
        4 => {
            let mut a = leaf::custom_scan_pg::ScopeKeyCode::new(oid, km.cast(), d as u64);
            let st = unsafe { a.call(err) };
            if st == SiftStatus::Ok {
                unsafe { *k_out = a.number0 };
            }
            st
        }
        5 => {
            let mut a = leaf::custom_scan_pg::ScopeKeyDatum::new(oid, km.cast(), k);
            let st = unsafe { a.call(err) };
            if st == SiftStatus::Ok {
                unsafe { *d_out = a.value0 as usize };
            }
            st
        }
        6 => {
            let mut a = leaf::custom_scan_pg::F2ScopePlanKeymap::new(oid, ord, rel.cast());
            let st = unsafe { a.call(err) };
            if st == SiftStatus::Ok {
                unsafe { *p0 = a.arg0 };
            }
            st
        }
        7 => {
            a.w[0] = 8;
            a.p[0] = rel.cast();
            unsafe { call_a(A_REL_META, &mut a, err) }
        }
        _ => {
            let mut env = leaf::primitives_pg::Catalog231::new(1);
            unsafe { env.call(err) };
            if !env.flag1 {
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
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut iv: F2sVarFind = unsafe { zeroed() };
    let mut w = leaf::custom_scan_pg::F2SFindVarWalk::new(de.cast(), (&raw mut iv).cast());
    crate::try_status!(unsafe { w.call(err) });
    let ok = !iv.bad && iv.ninputs > 0;
    *ok_out = ok;
    if !ok {
        return SiftStatus::Ok;
    }
    let mut td = leaf::custom_scan_pg::CreateTemplateTupleDesc::new(iv.max_dim + 1);
    let st = unsafe { td.call(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let desc = td.arg0;
    for a_idx in 0..=iv.max_dim {
        let mut e =
            leaf::custom_scan_pg::TupleDescInitEntry::new(INT4OID, a_idx + 1, -1, desc.cast());
        let _ = unsafe { e.call(err) };
    }
    for i in 0..iv.ninputs as usize {
        let inp = iv.inputs[i];
        let att = inp.dim + 1;
        let mut e = leaf::custom_scan_pg::TupleDescInitEntry::new(
            inp.in_type,
            att,
            inp.in_typmod,
            desc.cast(),
        );
        let _ = unsafe { e.call(err) };
        if inp.in_collid != 0 {
            let mut co = leaf::custom_scan_pg::TupleDescInitEntryCollation::new(
                inp.in_collid,
                att,
                desc.cast(),
            );
            let _ = unsafe { co.call(err) };
        }
    }
    let _ = unsafe { leaf::custom_scan_pg::TupdescFinalize::new(desc).with_status(err) };
    let (st, sl) =
        unsafe { leaf::custom_scan_pg::MakeSingleTupleTableSlot::new(desc).with_status(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut m = leaf::custom_scan_pg::Spec::new(css.cast());
    unsafe { m.call(err) };
    let ps = m.arg6;
    let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
    let mut ec = leaf::custom_scan_pg::CreateStandaloneExprContext {
        arg0: estate.cast(),
        ..Default::default()
    };
    crate::try_status!(unsafe { ec.call(err) });
    let mut se = leaf::custom_scan_pg::EcxtScantuple::new((ec.arg0).cast(), (sl.arg0).cast());
    unsafe { se.call(err) };
    let mut ie = leaf::custom_scan_pg::ExecInitExpr::new(de.cast(), ps.cast());
    crate::try_status!(unsafe { ie.call(err) });
    let in_bytes = (iv.ninputs as usize) * size_of::<CSiftScopeDerivedInput>();
    let in_buf = unsafe { pg_mcxt_alloc(ptr::null_mut(), in_bytes, 0, false, err) };
    if in_buf.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe {
        ptr::copy_nonoverlapping(iv.inputs.as_ptr(), in_buf.cast(), iv.ninputs as usize);
        *dd = CSiftScopeDerivedDim {
            state: ie.arg0,
            slot: sl.arg0,
            ectx: ec.arg0,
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
    nout: &mut i32,
    ok_out: &mut bool,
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
        let mut sn = leaf::custom_scan_pg::F2SFreshSnapshot::new(true);
        crate::try_status!(unsafe { sn.call(err) });
        sn.arg0
    };
    let mut ss = leaf::custom_scan_pg::ScopeSpecs::new(ord, owner.cast());
    let mut st = unsafe { ss.call(err) };
    let sspec = ss.arg0;
    if st == SiftStatus::Ok && !use_snap.is_null() && !sspec.is_null() {
        let heap = if is_table {
            base
        } else {
            let mut rm = leaf::primitives_pg::RelationGetDescr::new(base.cast());
            unsafe { rm.call(err) };
            let mut to = leaf::primitives_pg::TableOpen::new(rm.oid2, 1);
            st = unsafe { to.call(err) };
            to.arg0
        };
        if st == SiftStatus::Ok && !heap.is_null() {
            let old = unsafe { pg_mcxt_current() };
            let mut c1 = leaf::primitives_pg::MemAllocsetExactCreate::new(
                old.cast(),
                (c"sift scope cover members".as_ptr().cast_mut()).cast(),
            );
            st = unsafe { c1.call(err) };
            let cx: *mut HostMemCtx = c1.arg0.cast();
            if st == SiftStatus::Ok {
                unsafe { pg_mcxt_switch(cx) };
                let mut c2 = leaf::primitives_pg::MemAllocsetExactCreate::new(
                    cx.cast(),
                    (c"sift cover cursor".as_ptr().cast_mut()).cast(),
                );
                st = unsafe { c2.call(err) };
                let scx: *mut HostMemCtx = c2.arg0.cast();
                let mut mb = leaf::primitives_pg::MemBudgetBytes::new(SIFT_BUDGET_WORK_MEM, 1, 1);
                unsafe { mb.call(err) };
                let share = ((mb.value0 as usize) / 4).max(SIFT_MEM_GEN_BLOCK);
                let mut sm = [0u64; 16];
                let mut r: CSiftF2MemberRead = unsafe { zeroed() };
                r.out = sm.as_mut_ptr().cast();
                r.keys = &raw const key;
                r.nkeys = 1;
                let mut ms = leaf::primitives_pg::MemInitSub::new(
                    (&raw mut r.mem).cast(),
                    (c"agg_scope_dedup".as_ptr().cast_mut()).cast(),
                    cx.cast(),
                    share as u64,
                );
                unsafe { ms.call(err) };
                r.limit = (share / (size_of::<i64>() + size_of::<u32>()))
                    .min((i32::MAX - 1) as usize) as u32;
                let mut sb = leaf::custom_scan_pg::SpoolBudget {
                    value0: (share / 16) as u64,
                    ..Default::default()
                };
                if st == SiftStatus::Ok {
                    st = unsafe { sb.call(err) };
                    r.rows = sb.arg0;
                }
                if st == SiftStatus::Ok {
                    unsafe { pg_mcxt_switch(scx) };
                    let mut rm2 = leaf::custom_scan_pg::F2SReadMembers::new(
                        (&raw mut r).cast(),
                        heap.cast(),
                        owner.cast(),
                        sspec.cast(),
                        use_snap.cast(),
                        km.cast(),
                    );
                    st = unsafe { rm2.call(err) };
                    unsafe {
                        pg_mcxt_switch(cx);
                        sift_host_pg_mcxt_delete(scx, ptr::null_mut());
                    }
                }
                if st == SiftStatus::Ok && r.total <= r.limit {
                    if r.last.weight > 0 {
                        let mut sw = leaf::custom_scan_pg::SpoolBudget::new(
                            1,
                            r.rows.cast(),
                            (&raw mut r.last).cast(),
                            size_of::<CSiftF2MemberRow>() as u64,
                        );
                        let _ = unsafe { sw.call(err) };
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
                            let mut rw = leaf::custom_scan_pg::SpoolBudget {
                                index1: 2,
                                arg0: r.rows.cast(),
                                ..Default::default()
                            };
                            let _ = unsafe { rw.call(err) };
                            for i in 0..r.total as usize {
                                let mut row: CSiftF2MemberRow = unsafe { zeroed() };
                                let mut rd = leaf::custom_scan_pg::SpoolBudget::new(
                                    3,
                                    r.rows.cast(),
                                    (&raw mut row).cast(),
                                    size_of::<CSiftF2MemberRow>() as u64,
                                );
                                let _ = unsafe { rd.call(err) };
                                unsafe { *buf.add(i) = row.id };
                            }
                        }
                    }
                    *ok_out = true;
                }
                if !r.rows.is_null() {
                    let _cl = unsafe {
                        leaf::custom_scan_pg::SpoolBudget {
                            index1: 4,
                            arg0: r.rows.cast(),
                            ..Default::default()
                        }
                        .query()
                    };
                }
                let mut mu = F2AggLeafArgs::ws(5, 0).ptrs((&raw mut r.mem,));
                unsafe { call_a(A_MEM_TRACKER, &mut mu, ptr::null_mut()) };
                mu.w[0] = 1;
                unsafe { call_a(A_MEM_TRACKER, &mut mu, ptr::null_mut()) };
                unsafe {
                    pg_mcxt_switch(old);
                    sift_host_pg_mcxt_delete(cx, ptr::null_mut());
                }
            }
            if !is_table {
                let _tc = unsafe { leaf::primitives_pg::TableClose::new(heap.cast()).query() };
            }
        }
    }
    if snap.is_null() && !use_snap.is_null() {
        let _ur = unsafe {
            leaf::custom_scan_pg::F2SFreshSnapshot {
                arg0: use_snap,
                ..Default::default()
            }
            .query()
        };
    }
    st
}
