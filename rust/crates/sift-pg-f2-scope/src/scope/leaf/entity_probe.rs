use crate::f2::scope::common::Datum;
use crate::host::{call_a, call_c, pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_pfree};
use crate::shared::{A_REL_OPEN_CLOSE, A_STORE_META, A_TYPE_OP, F2AggLeafArgs};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntityOp {
    KeyCubes = 0,
    KeyCube = 1,
    EntityMonths = 2,
    PartitionDirty = 3,
    DeletedMembers = 4,
    DeltaRows = 5,
    DeltaRuns = 6,
    MemberCube = 7,
    ListCubeHeader = 8,
    ListCubeStrings = 9,
    ListCubeCells = 10,
    ListCubeKey = 11,
    Close = 12,
    MeasureMask = 13,
    RingColumn = 14,
    CoverLegs = 15,
    CoverValues = 16,
    Open = 17,
    OpenStorage = 18,
}
pub(crate) struct F2sPgEntityOpArgs {
    pub(crate) sc: *mut sift_abi::HostScope,
    pub(crate) op: EntityOp,
    pub(crate) a0: i64,
    pub(crate) a1: u32,
    pub(crate) span: ScopeSpanC,
    pub(crate) p0: *mut c_void,
    pub(crate) p1: *mut c_void,
    pub(crate) p2: *mut c_void,
    pub(crate) u_out: *mut u32,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn f2s_pg_entity_op(
    F2sPgEntityOpArgs {
        sc,
        op,
        a0,
        a1,
        span,
        p0,
        p1,
        p2,
        u_out,
        b_out,
        err,
    }: F2sPgEntityOpArgs,
) -> SiftStatus {
    unsafe {
        let mut a = F2AggLeafArgs::default()
            .ws_arr([4, a1])
            .ss_arr([op as i32])
            .is_arr([a0, span.lo, span.hi])
            .bs_arr([span.all, span.hi_open])
            .ptrs((sc, p0, p1, p2));
        let mut blegs_buf = [0u64; 16];
        if op == EntityOp::CoverLegs {
            a.p[3] = blegs_buf.as_mut_ptr().cast();
        }
        let st = call_c(201, &mut a, err);
        if st == SiftStatus::Ok {
            match op {
                EntityOp::KeyCube
                | EntityOp::EntityMonths
                | EntityOp::PartitionDirty
                | EntityOp::ListCubeHeader
                | EntityOp::CoverLegs => *b_out = a.b[0],
                EntityOp::ListCubeCells | EntityOp::RingColumn => {
                    *b_out = a.b[0];
                    *u_out = a.w[0];
                }
                EntityOp::DeletedMembers | EntityOp::CoverValues => *u_out = a.w[0],
                EntityOp::DeltaRuns => {
                    *p0.cast::<*mut c_void>() = a.p[0];
                    *u_out = a.w[0];
                }
                EntityOp::Open | EntityOp::OpenStorage => *p2.cast::<*mut c_void>() = a.p[0],
                _ => {}
            }
        }
        st
    }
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
pub(crate) struct BtreeCursorOpenArgs {
    pub(crate) ctx_io: *mut *mut c_void,
    pub(crate) uix_oid: u32,
    pub(crate) f0: bool,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) p0: *mut c_void,
    pub(crate) oid_out: *mut u32,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn btree_cursor_open(
    BtreeCursorOpenArgs {
        ctx_io,
        uix_oid,
        f0,
        snap,
        p0,
        oid_out,
        b_out,
        err,
    }: BtreeCursorOpenArgs,
) -> SiftStatus {
    let (st, io) = unsafe { leaf::primitives::IndexOpen::new(uix_oid, 1).with_status(err) };
    sift_pg_base::try_status!(st);
    let uix = io.arg0;
    let (st, eq) = unsafe { leaf::primitives::GetOpcode3014::new(14, uix).with_status(err) };
    sift_pg_base::try_status!(st);
    unsafe {
        *ctx_io = ptr::null_mut();
        *oid_out = eq.oid0;
        *b_out = eq.oid1 != 0;
    }
    if eq.oid1 == 0 {
        let _cl = unsafe {
            leaf::primitives::IndexClose {
                arg0: uix,
                ..Default::default()
            }
            .query()
        };
        return SiftStatus::Ok;
    }
    let m: *mut F2sBtreeCtx =
        unsafe { pg_mcxt_alloc(ptr::null_mut(), size_of::<F2sBtreeCtx>(), 0, true, err) }.cast();
    if m.is_null() {
        return SiftStatus::ErrOom;
    }
    let close_heap = !(!p0.is_null() && f0);
    let heap = if close_heap {
        let mut rm = leaf::primitives::RelationGetDescr::new(if !p0.is_null() { p0 } else { uix });
        unsafe { rm.call(err) };
        let mut to = leaf::primitives::TableOpen::new(rm.oid2, 1);
        crate::try_status!(unsafe { to.call(err) });
        to.arg0
    } else {
        p0
    };
    let mut sl = leaf::custom_scan::TableSlotCreate::new(heap);
    crate::try_status!(unsafe { sl.call(err) });
    let mut sc = leaf::custom_scan::IndexBeginscan::new(1, heap, uix, snap.cast());
    crate::try_status!(unsafe { sc.call(err) });
    let null_slot = if p0.is_null() {
        let mut ns = leaf::custom_scan::TableSlotCreate::new(heap);
        let _ = unsafe { ns.call(err) };
        let mut an = leaf::custom_scan::ExecStoreAllNullTuple::new(ns.arg0);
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
    SiftStatus::Ok
}
pub(crate) unsafe fn btree_cursor_probe(
    ctx_io: *mut *mut c_void,
    d0: Datum,
    p0: *mut c_void,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };

    let r = unsafe { &*bc };
    let mut a = leaf::custom_scan::ScanKeyInit::new(r.eq, d0 as u64, r.scan, r.slot);
    crate::try_status!(unsafe { a.call(err) });
    unsafe {
        *b_out = a.flag0;
        *p0.cast::<*mut c_void>() = r.slot;
    }
    if a.flag0 {
        let mut ga = leaf::custom_scan::SlotGetallattrs::new(r.slot);
        return unsafe { ga.call(err) };
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn btree_cursor_eval(
    ctx_io: *mut *mut c_void,
    f0: bool,
    ec: *mut c_void,
    p0: *mut c_void,
    p1: *mut c_void,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };

    let r = unsafe { &*bc };
    let saved = unsafe { *ec.cast::<*mut c_void>().add(1) };
    let mut se = F2AggLeafArgs::ws(9, 21).ptrs((ec, if f0 { r.slot } else { r.null_slot }));
    unsafe { call_c(200, &mut se, err) };
    let mut ev = leaf::custom_scan::ExecEvalExprSwitchContext::new(p0, ec);
    let st = unsafe { ev.call(err) };
    se.p[1] = saved;
    unsafe { call_c(200, &mut se, ptr::null_mut()) };
    if st == SiftStatus::Ok {
        unsafe {
            *p1.cast::<Datum>() = ev.value0 as usize;
            *b_out = ev.flag0;
        }
    }
    st
}
pub(crate) unsafe fn btree_cursor_matches(
    d0: Datum,
    p0: *mut c_void,
    p1: *mut c_void,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let att = p1 as isize as i32;
    let mut ga = leaf::custom_scan::SlotGetattr::new(att, p0);
    crate::try_status!(unsafe { ga.call(err) });
    if ga.flag0 {
        unsafe { *b_out = false };
        return SiftStatus::Ok;
    }
    let mut at = leaf::primitives::TupleDescAttr::new(9, att, ga.arg1);
    unsafe { at.call(err) };
    let mut eq = leaf::primitives::DatumImageEq::new(at.index1, ga.value0, d0 as u64, at.flag0);
    let st = unsafe { eq.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *b_out = eq.flag0 };
    }
    st
}
pub(crate) unsafe fn btree_cursor_close(ctx_io: *mut *mut c_void) -> SiftStatus {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };

    if !bc.is_null() {
        let r = unsafe { &*bc };
        let _a = unsafe { leaf::custom_scan::IndexEndscan::new(r.scan).query() };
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
    SiftStatus::Ok
}

pub(crate) unsafe fn index_store_pointer(
    a0: *mut c_void,
    p_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };

    a.w[0] = 3;
    a.p[0] = a0;
    let st = unsafe { call_a(A_STORE_META, &mut a, err) };
    if st == SiftStatus::Ok {
        set_p(a.p[0]);
    }
    st
}
unsafe fn two_level_step(
    step: i32,
    ints: [i32; 2],
    key: i64,
    pointers: [*mut c_void; 4],
    err: *mut SiftErrBuf,
    read: impl FnOnce(&F2AggLeafArgs),
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5])
        .ss_arr([step, ints[0], ints[1]])
        .is_arr([key]);
    a.p[..4].copy_from_slice(&pointers);
    let st = unsafe { call_c(201, &mut a, err) };
    if st == SiftStatus::Ok {
        read(&a);
    }
    st
}
pub(crate) struct ScopeReadinessArgs {
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) i_out: *mut i64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn scope_readiness(
    ScopeReadinessArgs {
        a0,
        b0,
        c0,
        d0,
        i0,
        i1,
        i_out,
        err,
    }: ScopeReadinessArgs,
) -> SiftStatus {
    unsafe {
        two_level_step(0, [i0, i1], 0, [a0, b0, c0, d0], err, |a| {
            sift_pg_base::guard::write_opt(i_out, a.i[0])
        })
    }
}
pub(crate) unsafe fn base_type(
    i0: i32,
    i1: i32,
    i_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();

    let set_i = |v: i64| {
        unsafe { sift_pg_base::guard::write_opt(i_out, v) };
    };

    a.w[0] = if i1 == 0 { 0 } else { 1 };
    a.w[1] = i0 as u32;
    let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
    if st == SiftStatus::Ok {
        set_i(i64::from(a.w[0]));
    }
    st
}
pub(crate) unsafe fn clause_text_equality(
    a0: *mut c_void,
    i0: i32,
    p_out: *mut *mut c_void,
    i_out: *mut i64,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };
    let set_i = |v: i64| {
        unsafe { sift_pg_base::guard::write_opt(i_out, v) };
    };
    let set_b = |v: bool| {
        unsafe { sift_pg_base::guard::write_opt(b_out, v) };
    };
    let mut a9 = leaf::preaggregate::AggSpecNvec::new(
        9,
        ptr::null_mut::<core::ffi::c_void>(),
        ptr::null_mut::<core::ffi::c_void>(),
        a0,
    );
    unsafe { a9.call(err) };
    let mut cl_buf = vec![0u8; a9.value0 as usize];
    let mut ba = leaf::preaggregate::AggClauseBind::new(
        unsafe { pg_list_nth(a9.arg1.cast(), i0 - 1) },
        a0,
        cl_buf.as_mut_ptr().cast(),
    );
    let st = unsafe { ba.call(err) };
    if st != SiftStatus::Ok || !ba.flag0 {
        set_b(false);
        return st;
    }
    let mut pi = leaf::preaggregate::Kind {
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
pub(crate) struct BindIndexQualsArgs {
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) i0: i32,
    pub(crate) p_out: *mut *mut c_void,
    pub(crate) i_out: *mut i64,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn bind_index_quals(
    BindIndexQualsArgs {
        a0,
        b0,
        d0,
        i0,
        p_out,
        i_out,
        b_out,
        err,
    }: BindIndexQualsArgs,
) -> SiftStatus {
    let set_i = |v: i64| {
        unsafe { sift_pg_base::guard::write_opt(i_out, v) };
    };
    let set_b = |v: bool| {
        unsafe { sift_pg_base::guard::write_opt(b_out, v) };
    };
    let ispec = unsafe { &*d0.cast::<crate::shared::CSiftAggSpec>() };
    let ext = unsafe { &*ispec.ext };
    let mut where_l = ext.r#where;
    let indpred = unsafe { *p_out.add(2) };
    if !indpred.is_null() {
        let mut mp = leaf::custom_scan::MakeAttrmap::new(a0, b0, indpred);
        crate::try_status!(unsafe { mp.call(err) });
        let pred = mp.arg0;
        let mut rest: *mut c_void = ptr::null_mut();
        let nw = unsafe { pg_list_len(where_l.cast()) };
        for idx in 0..nw {
            let q = unsafe { pg_list_nth(where_l.cast(), idx) };
            let mut imp = leaf::primitives::PredicateImpliedBy::new(true, q, pred);
            crate::try_status!(unsafe { imp.call(err) });
            if !imp.flag0 {
                let mut ap = leaf::primitives::Lappend::new(rest, q);
                let _ = unsafe { ap.call(err) };
                rest = ap.arg0;
            }
        }
        where_l = rest;
    }
    let mut sm = leaf::primitives::F2StoreOpen::new(a0, true);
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
            crate::scope::unnest::where_eval::SiftRsUnnestParseQualsArgs {
                host: a0,
                r: &r,
                where_list: where_l.cast(),
                star: *p_out.add(3),
                nstar: i0,
                preds_out: p_out.cast(),
                npred_out: &mut npo,
                state_out: &mut qstate,
                err,
            },
        )
    });
    set_i(i64::from(npo));
    let mut ok = qstate == crate::f2::scope::unnest::run::abi::UN_QUALS_EXACT;
    let vq = if ok && !ispec.vqual.is_null() {
        let mut offer: crate::shared::CSiftF2GranOffer = FromZeros::new_zeroed();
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
pub(crate) unsafe fn storage_read_step(
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    i0: i32,
    i1: i32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_b = |v: bool| {
        unsafe { sift_pg_base::guard::write_opt(b_out, v) };
    };
    let mut a = leaf::custom_scan::HorizonVacuumReadBegin::new(i0, i1, a0, b0, c0);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        set_b(a.flag0);
    }
    st
}
pub(crate) unsafe fn make_tuple_slot(
    a0: *mut c_void,
    p_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };

    use leaf::custom_scan::*;
    let (st, value) = {
        let (st, slot) = unsafe { MakeSingleTupleTableSlot::new(a0).with_status(err) };
        (st, slot.arg0)
    };
    if st == SiftStatus::Ok {
        set_p(value);
    }
    st
}
pub(crate) unsafe fn make_expression_context(
    p_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };

    use leaf::custom_scan::*;
    let (st, value) = {
        let (st, ctx) = unsafe { CreateStandaloneExprContext::new(true).with_status(err) };
        (st, ctx.arg0)
    };
    if st == SiftStatus::Ok {
        set_p(value);
    }
    st
}
pub(crate) unsafe fn drop_tuple_slot(a0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { leaf::custom_scan::ExecDropSingleTupleTableSlot::new(a0).call(err) }
}
pub(crate) unsafe fn free_expression_context(a0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { leaf::custom_scan::FreeExprContext::new(a0).call(err) }
}
pub(crate) unsafe fn reset_expression_context(a0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { leaf::custom_scan::ResetExprContext::new(a0).call(err) }
}

pub(crate) unsafe fn slot_step(
    a0: *mut c_void,
    i0: i32,
    i1: i32,
    k0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();

    if i0 < 0 {
        a.w[0] = 9;
        a.s[0] = 22;
        a.p[0] = a0;
        unsafe { call_c(200, &mut a, err) };
        let mut sl = leaf::custom_scan::TtsValues::new(21, a0);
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
        let mut sl = leaf::custom_scan::TtsValues::new(21, a0);
        unsafe {
            sl.call(err);
            *sl.arg1.cast::<bool>().add(i0 as usize) = false;
            *sl.arg0.cast::<Datum>().add(i0 as usize) = k0 as usize;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn spine_next_group(
    a0: *mut c_void,
    b0: *mut c_void,
    i0: i32,
    p_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };

    let mut a = leaf::custom_scan::TwoHashProbe::new(i0, a0, b0);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        set_p(a.arg0);
    }
    st
}
pub(crate) unsafe fn fold_group_batch(
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    i0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggGroupUpdateDistCells::new(i0, false, a0, b0, c0, d0);
    unsafe { a.call(err) }
}
pub(crate) unsafe fn fold_distinct_batch(
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    i0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggGroupUpdateDistCells::new(i0, true, a0, b0, c0, d0);
    unsafe { a.call(err) }
}
pub(crate) unsafe fn spine_key_value(
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    i0: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggVecPutDatum {
        index1: i0,
        arg0: a0,
        arg1: b0,
        arg2: c0,
        arg3: d0,
        ..Default::default()
    };
    unsafe { a.call(err) }
}
pub(crate) struct LoadScopeConfigArgs {
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn load_scope_config(
    LoadScopeConfigArgs {
        a0,
        b0,
        c0,
        d0,
        i0,
        i1,
        b_out,
        err,
    }: LoadScopeConfigArgs,
) -> SiftStatus {
    unsafe {
        two_level_step(1, [i0, i1], 0, [a0, b0, c0, d0], err, |a| {
            sift_pg_base::guard::write_opt(b_out, a.b[0])
        })
    }
}
pub(crate) struct PairLayoutSupportedArgs {
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn pair_layout_supported(
    PairLayoutSupportedArgs {
        a0,
        b0,
        c0,
        d0,
        i0,
        i1,
        b_out,
        err,
    }: PairLayoutSupportedArgs,
) -> SiftStatus {
    unsafe {
        two_level_step(2, [i0, i1], 0, [a0, b0, c0, d0], err, |a| {
            sift_pg_base::guard::write_opt(b_out, a.b[0])
        })
    }
}
pub(crate) struct ElementLeafSupportedArgs {
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn element_leaf_supported(
    ElementLeafSupportedArgs {
        a0,
        b0,
        c0,
        d0,
        i0,
        i1,
        b_out,
        err,
    }: ElementLeafSupportedArgs,
) -> SiftStatus {
    unsafe {
        two_level_step(3, [i0, i1], 0, [a0, b0, c0, d0], err, |a| {
            sift_pg_base::guard::write_opt(b_out, a.b[0])
        })
    }
}
pub(crate) struct ExcludedColumnSupportedArgs {
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) i0: i32,
    pub(crate) i1: i32,
    pub(crate) b_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn excluded_column_supported(
    ExcludedColumnSupportedArgs {
        a0,
        b0,
        c0,
        d0,
        i0,
        i1,
        b_out,
        err,
    }: ExcludedColumnSupportedArgs,
) -> SiftStatus {
    unsafe {
        two_level_step(4, [i0, i1], 0, [a0, b0, c0, d0], err, |a| {
            sift_pg_base::guard::write_opt(b_out, a.b[0])
        })
    }
}
pub(crate) unsafe fn star_dimension_pointer(
    a0: *mut c_void,
    i0: i32,
    p_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };

    let mut a = leaf::preaggregate::AggStarDimTry::new(i0, a0);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        set_p(a.arg0);
    }
    st
}
pub(crate) unsafe fn dimension_predicates_match(
    a0: *mut c_void,
    b0: *mut c_void,
    i0: i32,
    i1: i32,
    k0: i64,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        two_level_step(
            5,
            [i0, i1],
            k0,
            [a0, b0, ptr::null_mut(), ptr::null_mut()],
            err,
            |a| sift_pg_base::guard::write_opt(b_out, a.b[0]),
        )
    }
}
pub(crate) unsafe fn scope_member_set(
    scope: *mut c_void,
    members: *mut c_void,
    key: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pointers = [scope, members, ptr::null_mut(), ptr::null_mut()];
    unsafe { two_level_step(6, [0, 0], key, pointers, err, |_| ()) }
}
pub(crate) unsafe fn constant_fields(
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    p_out: *mut *mut c_void,
    i_out: *mut i64,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let set_p = |v: *mut c_void| {
        unsafe { sift_pg_base::guard::write_opt(p_out, v) };
    };
    let set_i = |v: i64| {
        unsafe { sift_pg_base::guard::write_opt(i_out, v) };
    };
    let set_b = |v: bool| {
        unsafe { sift_pg_base::guard::write_opt(b_out, v) };
    };
    let mut s = leaf::primitives::LeafAStripRelabel::new(a0);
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
