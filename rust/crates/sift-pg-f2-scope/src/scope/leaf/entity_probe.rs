//! Rust leaf wrappers & migrated orchestration for `f2_agg_pg_scope_ext.c`.

use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;

use crate::f2::scope::common::Datum;
use crate::host::call_a;
use crate::host::call_c;
use crate::host::pg_list_len;
use crate::host::pg_list_nth;
use crate::host::pg_mcxt_alloc;
use crate::host::pg_pfree;
use crate::shared::A_REL_OPEN_CLOSE;
use crate::shared::A_STORE_META;
use crate::shared::A_TYPE_OP;
use crate::shared::F2AggLeafArgs;

pub(crate) unsafe fn f2s_pg_entity_op(
    sc: *mut c_void,
    op: i32,
    a0: i64,
    a1: u32,
    span: ScopeSpanC,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u_out: *mut u32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([4, a1])
        .ss_arr([op])
        .is_arr([a0, span.lo, span.hi])
        .bs_arr([span.all, span.hi_open])
        .ptrs((sc, p0, p1, p2));
    let mut blegs_buf = [0u64; 16];
    if op == 15 {
        a.p[3] = blegs_buf.as_mut_ptr().cast();
    }
    let st = unsafe { call_c(201, &mut a, err) };
    if st == SiftStatus::Ok {
        match op {
            1 | 2 | 3 | 8 | 10 | 14 | 15 => unsafe { *b_out = a.b[0] },
            4 | 16 => unsafe { *u_out = a.w[0] },
            6 => unsafe {
                *p0.cast::<*mut c_void>() = a.p[0];
                *u_out = a.w[0];
            },
            17 | 18 => unsafe { *p2.cast::<*mut c_void>() = a.p[0] },
            _ => {}
        }
        if op == 10 || op == 14 {
            unsafe { *u_out = a.w[0] };
        }
    }
    st
}

#[repr(C)]
struct F2sBtreeCtx {
    heap: *mut HostRel,
    uix: *mut c_void,
    close_heap: bool,
    eq: u32,
    slot: *mut c_void,
    null_slot: *mut c_void,
    scan: *mut c_void,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_btree_op(
    ctx_io: *mut *mut c_void,
    op: i32,
    uix_oid: u32,
    f0: bool,
    snap: *mut c_void,
    d0: Datum,
    ec: *mut c_void,
    p0: *mut c_void,
    p1: *mut c_void,
    oid_out: *mut u32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };
    if op == 4 {
        if !bc.is_null() {
            let r = unsafe { &*bc };
            let _a = unsafe { leaf::custom_scan_pg::IndexEndscan::new(r.scan).query() };
            let mut ds = F2AggLeafArgs::ws(9, 16).ptrs((r.slot,));
            unsafe { call_c(200, &mut ds, ptr::null_mut()) };
            if !r.null_slot.is_null() {
                ds.p[0] = r.null_slot;
                unsafe { call_c(200, &mut ds, ptr::null_mut()) };
            }
            let mut cl = F2AggLeafArgs::ws(7, 0).ptrs((r.uix,));
            unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, ptr::null_mut()) };
            if r.close_heap {
                cl.w[0] = 6;
                cl.p[0] = r.heap.cast();
                unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, ptr::null_mut()) };
            }
            unsafe { pg_pfree(bc.cast()) };
        }
        return SiftStatus::Ok;
    }
    if op == 0 {
        let (st, io) = unsafe { leaf::primitives_pg::IndexOpen::new(uix_oid, 1).with_status(err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let uix = io.arg0;
        let (st, eq) =
            unsafe { leaf::primitives_pg::GetOpcode3014::new(14, uix.cast()).with_status(err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            *ctx_io = ptr::null_mut();
            *oid_out = eq.oid0;
            *b_out = eq.oid1 != 0;
        }
        if eq.oid1 == 0 {
            let _cl = unsafe {
                leaf::primitives_pg::IndexClose {
                    arg0: uix.cast(),
                    ..Default::default()
                }
                .query()
            };
            return SiftStatus::Ok;
        }
        let m: *mut F2sBtreeCtx =
            unsafe { pg_mcxt_alloc(ptr::null_mut(), size_of::<F2sBtreeCtx>(), 0, true, err) }
                .cast();
        if m.is_null() {
            return SiftStatus::ErrOom;
        }
        let close_heap = !(!p0.is_null() && f0);
        let heap = if close_heap {
            let mut rm = leaf::primitives_pg::RelationGetDescr::new(
                (if !p0.is_null() { p0 } else { uix }).cast(),
            );
            unsafe { rm.call(err) };
            let mut to = leaf::primitives_pg::TableOpen::new(rm.oid2, 1);
            crate::try_status!(unsafe { to.call(err) });
            to.arg0
        } else {
            p0
        };
        let mut sl = leaf::custom_scan_pg::TableSlotCreate::new(heap.cast());
        crate::try_status!(unsafe { sl.call(err) });
        let mut sc =
            leaf::custom_scan_pg::IndexBeginscan::new(1, heap.cast(), uix.cast(), snap.cast());
        crate::try_status!(unsafe { sc.call(err) });
        let null_slot = if p0.is_null() {
            let mut ns = leaf::custom_scan_pg::TableSlotCreate::new(heap.cast());
            let _ = unsafe { ns.call(err) };
            let mut an = leaf::custom_scan_pg::ExecStoreAllNullTuple::new((ns.arg0).cast());
            let _ = unsafe { an.call(err) };
            ns.arg0
        } else {
            ptr::null_mut()
        };
        unsafe {
            *m = F2sBtreeCtx {
                heap: heap.cast(),
                uix,
                close_heap,
                eq: eq.oid1,
                slot: sl.arg0,
                null_slot,
                scan: sc.arg0,
            };
            *ctx_io = m.cast();
        }
        return SiftStatus::Ok;
    }
    if op == 1 {
        let r = unsafe { &*bc };
        let mut a =
            leaf::custom_scan_pg::ScanKeyInit::new(r.eq, d0 as u64, r.scan.cast(), r.slot.cast());
        crate::try_status!(unsafe { a.call(err) });
        unsafe {
            *b_out = a.flag0;
            *p0.cast::<*mut c_void>() = r.slot;
        }
        if a.flag0 {
            let mut ga = leaf::custom_scan_pg::SlotGetallattrs::new(r.slot.cast());
            return unsafe { ga.call(err) };
        }
        return SiftStatus::Ok;
    }
    if op == 2 {
        let r = unsafe { &*bc };
        // Save/restore `ec->ecxt_scantuple` (offset 8 of ExprContext: NodeTag:4,pad:4,ecxt_scantuple:8).
        let saved = unsafe { *ec.cast::<*mut c_void>().add(1) };
        let mut se = F2AggLeafArgs::ws(9, 21).ptrs((ec, if f0 { r.slot } else { r.null_slot }));
        unsafe { call_c(200, &mut se, err) };
        let mut ev = leaf::custom_scan_pg::ExecEvalExprSwitchContext::new(p0.cast(), ec.cast());
        let st = unsafe { ev.call(err) };
        se.p[1] = saved;
        unsafe { call_c(200, &mut se, ptr::null_mut()) };
        if st == SiftStatus::Ok {
            unsafe {
                *p1.cast::<Datum>() = ev.value0 as usize;
                *b_out = ev.flag0;
            }
        }
        return st;
    }
    // op == 3
    let att = p1 as isize as i32;
    let mut ga = leaf::custom_scan_pg::SlotGetattr::new(att, p0.cast());
    crate::try_status!(unsafe { ga.call(err) });
    if ga.flag0 {
        unsafe { *b_out = false };
        return SiftStatus::Ok;
    }
    let mut at = leaf::primitives_pg::TupleDescAttr::new(9, att, (ga.arg1).cast());
    unsafe { at.call(err) };
    let mut eq = leaf::primitives_pg::DatumImageEq::new(at.index1, ga.value0, d0 as u64, at.flag0);
    let st = unsafe { eq.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *b_out = eq.flag0 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2s_pg_two_op(
    op: i32,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    i0: i32,
    i1: i32,
    k0: i64,
    p_out: *mut *mut c_void,
    i_out: *mut i64,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    let set_p = |v: *mut c_void| {
        if !p_out.is_null() {
            unsafe { *p_out = v };
        }
    };
    let set_i = |v: i64| {
        if !i_out.is_null() {
            unsafe { *i_out = v };
        }
    };
    let set_b = |v: bool| {
        if !b_out.is_null() {
            unsafe { *b_out = v };
        }
    };
    match op {
        0 => {
            a.w[0] = 3;
            a.p[0] = a0;
            let st = unsafe { call_a(A_STORE_META, &mut a, err) };
            if st == SiftStatus::Ok {
                set_p(a.p[0]);
            }
            st
        }
        1..=5 => {
            let mut a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([op - 1, i0, i1])
                .ptrs((a0, b0, c0, d0));
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok {
                if op == 1 {
                    set_i(a.i[0]);
                } else {
                    set_b(a.b[0]);
                }
            }
            st
        }
        6 => {
            let mut a = leaf::preaggregate_pg::AggStarDimTry::new(i0, a0.cast());
            let st = unsafe { a.call(err) };
            if st == SiftStatus::Ok {
                set_p(a.arg0);
            }
            st
        }
        7 | 8 => {
            let mut a = F2AggLeafArgs::default()
                .ws_arr([5])
                .ss_arr([op - 2, i0, i1])
                .is_arr([k0])
                .ptrs((a0, b0));
            let st = unsafe { call_c(201, &mut a, err) };
            if st == SiftStatus::Ok && op == 7 {
                set_b(a.b[0]);
            }
            st
        }
        9 => {
            let mut s = leaf::primitives_pg::LeafAStripRelabel::new(a0.cast());
            unsafe { s.call(err) };
            set_p(s.arg0);
            let u = unsafe { node_view(s.arg0, false) };
            let is_c = u.kind == 2;
            set_b(is_c);
            if is_c {
                set_i(i64::from(u.type_id));
                unsafe {
                    *b0.cast::<Datum>() = u.value as usize;
                    *c0.cast::<bool>() = u.is_null;
                }
            }
            SiftStatus::Ok
        }
        10 => {
            a.w[0] = if i1 == 0 { 0 } else { 1 };
            a.w[1] = i0 as u32;
            let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                set_i(i64::from(a.w[0]));
            }
            st
        }
        11 => {
            let mut a9 = leaf::preaggregate_pg::AggSpecNvec::new(
                9,
                (ptr::null_mut::<core::ffi::c_void>()).cast(),
                (ptr::null_mut::<core::ffi::c_void>()).cast(),
                a0.cast(),
            );
            unsafe { a9.call(err) };
            let mut cl_buf = vec![0u8; a9.value0 as usize];
            let mut ba = leaf::preaggregate_pg::AggClauseBind::new(
                (unsafe { pg_list_nth(a9.arg1, i0 - 1) }).cast(),
                a0.cast(),
                cl_buf.as_mut_ptr().cast(),
            );
            let st = unsafe { ba.call(err) };
            if st != SiftStatus::Ok || !ba.flag0 {
                set_b(false);
                return st;
            }
            let mut pi = leaf::preaggregate_pg::Kind {
                oid0: 1,
                index0: 2,
                arg0: cl_buf.as_mut_ptr().cast(),
                ..Default::default()
            };
            unsafe { pi.call(err) };
            let ok = pi.index0 == 1 && pi.oid0 == 0 && pi.oid1 == 2;
            set_b(ok);
            if ok {
                set_p(pi.arg1);
                set_i(i64::from(pi.oid3));
            }
            SiftStatus::Ok
        }
        12 => {
            // Op 12: map indpred, filter where, parse quals, compile vqual!
            let ispec = unsafe { &*d0.cast::<crate::shared::CSiftAggSpec>() };
            let ext = unsafe { &*ispec.ext };
            let mut where_l = ext.r#where;
            let indpred = unsafe { *p_out.add(2) };
            if !indpred.is_null() {
                let mut mp =
                    leaf::custom_scan_pg::MakeAttrmap::new(a0.cast(), b0.cast(), indpred.cast());
                crate::try_status!(unsafe { mp.call(err) });
                let pred = mp.arg0;
                let mut rest: *mut c_void = ptr::null_mut();
                let nw = unsafe { pg_list_len(where_l) };
                for idx in 0..nw {
                    let q = unsafe { pg_list_nth(where_l, idx) };
                    let mut imp =
                        leaf::primitives_pg::PredicateImpliedBy::new(true, q.cast(), pred.cast());
                    crate::try_status!(unsafe { imp.call(err) });
                    if !imp.flag0 {
                        let mut ap = leaf::primitives_pg::Lappend::new(rest.cast(), q.cast());
                        let _ = unsafe { ap.call(err) };
                        rest = ap.arg0;
                    }
                }
                where_l = rest;
            }
            let mut sm = leaf::primitives_pg::F2StoreOpen::new(a0.cast(), true);
            let _ = unsafe { sm.call(err) };
            let r = crate::f2::scope::unnest::run::abi::CUnLeaves {
                schema: sm.arg1.cast(),
                first: sm.arg2.cast(),
                key_leaf: sm.arg4.cast(),
            };
            let mut qstate = 0u32;
            let mut npo = 0i32;
            crate::try_status!(unsafe {
                crate::f2::scope::unnest::where_eval::sift_rs_unnest_parse_quals(
                    a0,
                    &raw const r,
                    where_l,
                    *p_out.add(3),
                    i0,
                    p_out.cast(),
                    &mut npo,
                    &mut qstate,
                    err,
                )
            });
            set_i(i64::from(npo));
            let mut ok = qstate == crate::f2::scope::unnest::run::abi::UN_QUALS_EXACT;
            let vq = if ok && !ispec.vqual.is_null() {
                let mut offer: crate::shared::CSiftF2GranOffer = unsafe { zeroed() };
                offer.rel = a0.cast();
                offer.schema = sm.arg1.cast();
                unsafe { crate::host::vqual_compile_inner(d0.cast(), &raw const offer, err) }
            } else {
                ptr::null_mut()
            };
            unsafe { *p_out.add(1) = vq.cast() };
            ok = ok && (ispec.vqual.is_null() || !vq.is_null());
            set_b(ok);
            SiftStatus::Ok
        }
        13 => {
            let mut a = leaf::custom_scan_pg::HorizonVacuumReadBegin::new(
                i0,
                i1,
                a0.cast(),
                b0.cast(),
                c0.cast(),
            );
            let st = unsafe { a.call(err) };
            if st == SiftStatus::Ok {
                set_b(a.flag0);
            }
            st
        }
        14 => {
            let st = match i0 {
                0 => {
                    let mut a = leaf::custom_scan_pg::MakeSingleTupleTableSlot::new(a0.cast());
                    unsafe { a.call(err) }
                }
                1 => {
                    let mut a = leaf::custom_scan_pg::CreateStandaloneExprContext::new(true);
                    unsafe { a.call(err) }
                }
                2 => {
                    let mut a = leaf::custom_scan_pg::ExecDropSingleTupleTableSlot::new(a0.cast());
                    unsafe { a.call(err) }
                }
                3 => {
                    let mut a = leaf::custom_scan_pg::FreeExprContext::new(a0.cast());
                    unsafe { a.call(err) }
                }
                _ => {
                    let mut a = leaf::custom_scan_pg::ResetExprContext::new(a0.cast());
                    unsafe { a.call(err) }
                }
            };
            if st == SiftStatus::Ok {
                set_p(if i0 <= 1 { a.p[0] } else { ptr::null_mut() });
            }
            st
        }
        15 => {
            if i0 < 0 {
                a.w[0] = 9;
                a.s[0] = 22;
                a.p[0] = a0;
                unsafe { call_c(200, &mut a, err) };
                let mut sl = leaf::custom_scan_pg::TtsValues::new(21, a0.cast());
                unsafe { sl.call(err) };
                let n = sl.index0 as usize;
                unsafe {
                    ptr::write_bytes(sl.arg1.cast::<bool>(), 1, n);
                    ptr::write_bytes(sl.arg0.cast::<Datum>(), 0, n);
                }
                SiftStatus::Ok
            } else if i1 != 0 {
                a.w[0] = 9;
                a.s[0] = 23;
                a.p[0] = a0;
                unsafe { call_c(200, &mut a, err) }
            } else {
                let mut sl = leaf::custom_scan_pg::TtsValues::new(21, a0.cast());
                unsafe { sl.call(err) };
                unsafe {
                    *sl.arg1.cast::<bool>().add(i0 as usize) = false;
                    *sl.arg0.cast::<Datum>().add(i0 as usize) = k0 as usize;
                }
                SiftStatus::Ok
            }
        }
        16 => {
            let mut a = leaf::custom_scan_pg::TwoHashProbe::new(i0, a0.cast(), b0.cast());
            let st = unsafe { a.call(err) };
            if st == SiftStatus::Ok {
                set_p(a.arg0);
            }
            st
        }
        17 | 18 => {
            let mut a = leaf::custom_scan_pg::AggGroupUpdateDistCells::new(
                i0,
                op == 18,
                a0.cast(),
                b0.cast(),
                c0.cast(),
                d0.cast(),
            );
            unsafe { a.call(err) }
        }
        _ => {
            let mut a = leaf::custom_scan_pg::AggVecPutDatum {
                index1: i0,
                arg0: a0.cast(),
                arg1: b0.cast(),
                arg2: c0.cast(),
                arg3: d0.cast(),
                ..Default::default()
            };
            unsafe { a.call(err) }
        }
    }
}
