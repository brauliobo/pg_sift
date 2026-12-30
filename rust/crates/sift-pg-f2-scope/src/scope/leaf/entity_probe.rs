use crate::f2::scope::common::Datum;
use crate::host::{pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_pfree};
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
    Close = 12,
    MeasureMask = 13,
    RingColumn = 14,
    CoverLegs = 15,
    CoverValues = 16,
    Open = 17,
    OpenStorage = 18,
}
pub(crate) unsafe fn f2s_pg_entity_op(
    sc: *mut sift_abi::HostScope,
    op: EntityOp,
    a0: i64,
    a1: u32,
    span: ScopeSpanC,
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    u_out: *mut u32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf::custom_scan::f2s_pg_entity_op(
            sc,
            op as i32,
            a0,
            a1,
            span,
            p0.cast(),
            p1.cast(),
            p2.cast(),
            u_out,
            b_out,
            err,
        )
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
pub(crate) unsafe fn btree_cursor_open(
    ctx_io: *mut *mut u8,
    uix_oid: u32,
    f0: bool,
    snap: *mut sift_abi::HostSnap,
    p0: *mut u8,
    oid_out: *mut u32,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (st, io) = unsafe { leaf::primitives::IndexOpen::new(uix_oid, 1).with_status(err) };
        sift_pg_base::try_status!(st);
        let uix = io.arg0;
        let (st, eq) =
            unsafe { leaf::primitives::GetOpcode3014::new(14, uix.cast()).with_status(err) };
        sift_pg_base::try_status!(st);
        unsafe {
            *ctx_io = ptr::null_mut();
            *oid_out = eq.oid0;
            *b_out = eq.oid1 != 0;
        }
        if eq.oid1 == 0 {
            let _cl = unsafe {
                leaf::primitives::IndexClose {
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
            let mut rm = leaf::primitives::RelationGetDescr::new(if !p0.is_null() {
                p0.cast()
            } else {
                uix.cast()
            });
            unsafe { rm.call(err) };
            let mut to = leaf::primitives::TableOpen::new(rm.oid2, 1);
            crate::try_status!(unsafe { to.call(err) });
            to.arg0
        } else {
            p0.cast()
        };
        let mut sl = leaf::custom_scan::TableSlotCreate::new(heap.cast());
        crate::try_status!(unsafe { sl.call(err) });
        let mut sc =
            leaf::custom_scan::IndexBeginscan::new(1, heap.cast(), uix.cast(), snap.cast());
        crate::try_status!(unsafe { sc.call(err) });
        let null_slot = if p0.is_null() {
            let mut ns = leaf::custom_scan::TableSlotCreate::new(heap.cast());
            let _ = unsafe { ns.call(err) };
            let mut an = leaf::custom_scan::ExecStoreAllNullTuple::new(ns.arg0.cast());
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
                slot: sl.arg0.cast(),
                null_slot: null_slot.cast(),
                scan: sc.arg0.cast(),
            };
            *ctx_io = m.cast();
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn btree_cursor_probe(
    ctx_io: *mut *mut u8,
    d0: Datum,
    p0: *mut u8,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
            ptr::null_mut()
        } else {
            unsafe { (*ctx_io).cast() }
        };

        let r = unsafe { &*bc };
        let mut a =
            leaf::custom_scan::ScanKeyInit::new(r.eq, d0 as u64, r.scan.cast(), r.slot.cast());
        crate::try_status!(unsafe { a.call(err) });
        unsafe {
            *b_out = a.flag0;
            *p0.cast::<*mut u8>() = r.slot.cast();
        }
        if a.flag0 {
            let mut ga = leaf::custom_scan::SlotGetallattrs::new(r.slot.cast());
            return unsafe { ga.call(err) };
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn btree_cursor_eval(
    ctx_io: *mut *mut u8,
    f0: bool,
    ec: *mut u8,
    p0: *mut u8,
    p1: *mut u8,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
            ptr::null_mut()
        } else {
            unsafe { (*ctx_io).cast() }
        };

        let r = unsafe { &*bc };
        let saved = unsafe { *ec.cast::<*mut u8>().add(1) };
        let mut se = leaf::custom_scan::EcxtScantuple::new(
            ec.cast(),
            if f0 {
                r.slot.cast()
            } else {
                r.null_slot.cast()
            },
        );
        unsafe { se.call(err) };
        let mut ev = leaf::custom_scan::ExecEvalExprSwitchContext::new(p0.cast(), ec.cast());
        let st = unsafe { ev.call(err) };
        se.arg1 = saved.cast();
        unsafe { se.call(ptr::null_mut()) };
        if st == SiftStatus::Ok {
            unsafe {
                *p1.cast::<Datum>() = ev.value0 as usize;
                *b_out = ev.flag0;
            }
        }
        st
    })
}
pub(crate) unsafe fn btree_cursor_matches(
    d0: Datum,
    p0: *mut u8,
    p1: *mut u8,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let att = p1 as isize as i32;
        let mut ga = leaf::custom_scan::SlotGetattr::new(att, p0.cast());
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
    })
}
pub(crate) unsafe fn btree_cursor_close(ctx_io: *mut *mut u8) -> SiftStatus {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };

    if !bc.is_null() {
        let r = unsafe { &*bc };
        unsafe {
            leaf::custom_scan::IndexEndscan::new(r.scan.cast()).query();
            leaf::custom_scan::ExecDropSingleTupleTableSlot::new(r.slot.cast()).query();
            if !r.null_slot.is_null() {
                leaf::custom_scan::ExecDropSingleTupleTableSlot::new(r.null_slot.cast()).query();
            }
            leaf::primitives::IndexClose::new(0, r.uix.cast()).query();
            if r.close_heap {
                leaf::primitives::TableClose::new(r.heap.cast()).query();
            }
            pg_pfree(bc.cast());
        }
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn index_store_pointer(
    a0: *mut u8,
    p_out: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::primitives::F2StoreOpen223::default();
            a.arg0 = a0.cast();
            let st = a.call(err);
            if st == SiftStatus::Ok {
                sift_pg_base::guard::write_opt(p_out, a.arg0.cast());
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn scope_readiness(
    a0: *mut u8,
    b0: *mut u8,
    _c0: *mut u8,
    _d0: *mut u8,
    _i0: i32,
    _i1: i32,
    i_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut value = 0;
        let st = leaf::custom_scan::scope_readiness(a0.cast(), b0.cast(), &mut value, err);
        if st.is_ok() {
            sift_pg_base::guard::write_opt(i_out, value);
        }
        st
    }
}
pub(crate) unsafe fn base_type(
    i0: i32,
    i1: i32,
    i_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, ty) = unsafe {
        if i1 == 0 {
            let (st, r) = leaf::primitives::GetBaseType::new(i0 as u32).with_status(err);
            (st, r.oid0)
        } else {
            let (st, r) = leaf::primitives::GetElementType::new(1, i0 as u32).with_status(err);
            (st, r.oid0)
        }
    };
    if st.is_ok() {
        unsafe { sift_pg_base::guard::write_opt(i_out, i64::from(ty)) };
    }
    st
}
pub(crate) unsafe fn clause_text_equality(
    a0: *mut u8,
    i0: i32,
    p_out: *mut *mut u8,
    i_out: *mut i64,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_p = |v: *mut u8| {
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
            ptr::null_mut::<core::ffi::c_void>().cast(),
            a0.cast(),
        );
        unsafe { a9.call(err) };
        let mut cl_buf = vec![0u8; a9.value0 as usize];
        let mut ba = leaf::preaggregate::AggClauseBind::new(
            unsafe { pg_list_nth(a9.arg1.cast(), i0 - 1).cast() },
            a0.cast(),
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
            set_p(pi.arg1.cast());
            set_i(i64::from(pi.oid3));
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn bind_index_quals(
    a0: *mut u8,
    b0: *mut u8,
    d0: *mut u8,
    i0: i32,
    p_out: *mut *mut u8,
    i_out: *mut i64,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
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
            let mut mp = leaf::custom_scan::MakeAttrmap::new(a0.cast(), b0.cast(), indpred.cast());
            crate::try_status!(unsafe { mp.call(err) });
            let pred = mp.arg0;
            let mut rest: *mut u8 = ptr::null_mut();
            let nw = unsafe { pg_list_len(where_l.cast()) };
            for idx in 0..nw {
                let q = unsafe { pg_list_nth(where_l.cast(), idx) };
                let mut imp =
                    leaf::primitives::PredicateImpliedBy::new(true, q.cast(), pred.cast());
                crate::try_status!(unsafe { imp.call(err) });
                if !imp.flag0 {
                    let mut ap = leaf::primitives::Lappend::new(rest.cast(), q);
                    let _ = unsafe { ap.call(err) };
                    rest = ap.arg0.cast();
                }
            }
            where_l = rest.cast();
        }
        let mut sm = leaf::primitives::F2StoreOpen::new(a0.cast(), true);
        let _ = unsafe { sm.call(err) };
        let r = crate::f2::scope::unnest::run::abi::CUnLeaves {
            schema: sm.arg1.cast(),
            first: sm.arg2.cast(),
            key_leaf: sm.arg4.cast(),
        };
        let mut qstate = 0u32;
        let mut npo = 0i32;
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                crate::f2::scope::unnest::where_eval::sift_rs_unnest_parse_quals(
                    a0.cast(),
                    &r,
                    where_l.cast(),
                    (*p_out.add(3)).cast(),
                    i0,
                    p_out.cast(),
                    &mut npo,
                    &mut qstate,
                ),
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
    })
}
pub(crate) unsafe fn storage_read_step(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    i0: i32,
    i1: i32,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_b = |v: bool| {
            unsafe { sift_pg_base::guard::write_opt(b_out, v) };
        };
        let mut a =
            leaf::custom_scan::HorizonVacuumReadBegin::new(i0, i1, a0.cast(), b0.cast(), c0.cast());
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            set_b(a.flag0);
        }
        st
    })
}
pub(crate) unsafe fn make_tuple_slot(
    a0: *mut u8,
    p_out: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_p = |v: *mut u8| {
            unsafe { sift_pg_base::guard::write_opt(p_out, v) };
        };

        use leaf::custom_scan::*;
        let (st, value) = {
            let (st, slot) = unsafe { MakeSingleTupleTableSlot::new(a0.cast()).with_status(err) };
            (st, slot.arg0)
        };
        if st == SiftStatus::Ok {
            set_p(value.cast());
        }
        st
    })
}
pub(crate) unsafe fn make_expression_context(
    p_out: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_p = |v: *mut u8| {
            unsafe { sift_pg_base::guard::write_opt(p_out, v) };
        };

        use leaf::custom_scan::*;
        let (st, value) = {
            let (st, ctx) = unsafe { CreateStandaloneExprContext::new(true).with_status(err) };
            (st, ctx.arg0)
        };
        if st == SiftStatus::Ok {
            set_p(value.cast());
        }
        st
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) drop_tuple_slot(a0: *mut u8) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { leaf::custom_scan::ExecDropSingleTupleTableSlot::new(a0.cast()).call(err) });
    pub(crate) free_expression_context(a0: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => leaf::custom_scan::FreeExprContext::new(a0.cast()).call(err);
    pub(crate) reset_expression_context(a0: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => leaf::custom_scan::ResetExprContext::new(a0.cast()).call(err);
}

pub(crate) unsafe fn slot_step(
    a0: *mut u8,
    i0: i32,
    i1: i32,
    k0: i64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        if i0 < 0 {
            let mut a = leaf::custom_scan::ExecClearTuple::new(a0.cast());
            unsafe { a.call(err) };
            let mut sl = leaf::custom_scan::TtsValues::new(21, a0.cast());
            unsafe { sl.call(err) };
            let n = sl.index0 as usize;
            unsafe {
                sift_pg_base::guard::opt_slice_mut(sl.arg1.cast::<u8>(), n).fill(1);
                {
                    let ptr: *mut Datum = sl.arg0.cast();
                    sift_pg_base::guard::opt_slice_mut(ptr, n)
                }
                .fill(0);
            }
            SiftStatus::Ok
        } else if i1 != 0 {
            let mut a = leaf::custom_scan::ExecStoreVirtualTuple::default();
            a.arg0 = a0.cast();
            unsafe { a.call(err) }
        } else {
            let mut sl = leaf::custom_scan::TtsValues::new(21, a0.cast());
            unsafe {
                sl.call(err);
                *sl.arg1.cast::<bool>().add(i0 as usize) = false;
                *sl.arg0.cast::<Datum>().add(i0 as usize) = k0 as usize;
            }
            SiftStatus::Ok
        }
    })
}
pub(crate) unsafe fn spine_next_group(
    a0: *mut u8,
    b0: *mut u8,
    i0: i32,
    p_out: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_p = |v: *mut u8| {
            unsafe { sift_pg_base::guard::write_opt(p_out, v) };
        };

        let mut a = leaf::custom_scan::TwoHashProbe::new(i0, a0.cast(), b0.cast());
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            set_p(a.arg0.cast());
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn fold_group_batch(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggGroupUpdateDistCells::new(
                i0,
                false,
                a0.cast(),
                b0.cast(),
                c0.cast(),
                d0.cast(),
            );
            a.call(err)
        })
    }
}
#[inline]
pub(crate) unsafe fn fold_distinct_batch(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggGroupUpdateDistCells::new(
                i0,
                true,
                a0.cast(),
                b0.cast(),
                c0.cast(),
                d0.cast(),
            );
            a.call(err)
        })
    }
}
#[inline]
pub(crate) unsafe fn spine_key_value(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggVecPutDatum {
                index1: i0,
                arg0: a0.cast(),
                arg1: b0.cast(),
                arg2: c0.cast(),
                arg3: d0.cast(),
                ..Default::default()
            };
            a.call(err)
        })
    }
}
pub(crate) unsafe fn load_scope_config(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
    _i1: i32,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let st = unsafe {
            leaf::custom_scan::scope_storage_config(
                a0.cast(),
                b0.cast(),
                c0.cast(),
                d0.cast(),
                i0,
                err,
            )
        };
        if st.is_ok() {
            unsafe { sift_pg_base::guard::write_opt(b_out, false) };
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn pair_layout_supported(
    a0: *mut u8,
    b0: *mut u8,
    _c0: *mut u8,
    _d0: *mut u8,
    _i0: i32,
    _i1: i32,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut yes = false;
            let st = leaf::custom_scan::scope_lists_possible(a0.cast(), b0.cast(), &mut yes, err);
            if st.is_ok() {
                sift_pg_base::guard::write_opt(b_out, yes);
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn element_leaf_supported(
    a0: *mut u8,
    _b0: *mut u8,
    _c0: *mut u8,
    _d0: *mut u8,
    i0: i32,
    _i1: i32,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut yes = false;
            let st = leaf::custom_scan::scope_list_value(a0.cast(), i0, &mut yes, err);
            if st.is_ok() {
                sift_pg_base::guard::write_opt(b_out, yes);
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn excluded_column_supported(
    a0: *mut u8,
    _b0: *mut u8,
    _c0: *mut u8,
    _d0: *mut u8,
    i0: i32,
    i1: i32,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut yes = false;
            let st = leaf::custom_scan::scope_exclusion(a0.cast(), i0, i1, &mut yes, err);
            if st.is_ok() {
                sift_pg_base::guard::write_opt(b_out, yes);
            }
            st
        })
    }
}
pub(crate) unsafe fn star_dimension_pointer(
    a0: *mut u8,
    i0: i32,
    p_out: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_p = |v: *mut u8| {
            unsafe { sift_pg_base::guard::write_opt(p_out, v) };
        };

        let mut a = leaf::preaggregate::AggStarDimTry::new(i0, a0.cast());
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            set_p(a.arg0.cast());
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn dimension_predicates_match(
    a0: *mut u8,
    _b0: *mut u8,
    i0: i32,
    i1: i32,
    k0: i64,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut yes = false;
            let st = leaf::custom_scan::scope_payload_equal(a0.cast(), k0, i0, i1, &mut yes, err);
            if st.is_ok() {
                sift_pg_base::guard::write_opt(b_out, yes);
            }
            st
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) scope_member_set(scope: *mut u8, members: *mut u8, key: i64) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { leaf::custom_scan::scope_key_members(scope.cast(), members.cast(), &mut { key }, err) });
}
pub(crate) unsafe fn constant_fields(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    p_out: *mut *mut u8,
    i_out: *mut i64,
    b_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let set_p = |v: *mut u8| {
            unsafe { sift_pg_base::guard::write_opt(p_out, v) };
        };
        let set_i = |v: i64| {
            unsafe { sift_pg_base::guard::write_opt(i_out, v) };
        };
        let set_b = |v: bool| {
            unsafe { sift_pg_base::guard::write_opt(b_out, v) };
        };
        let mut s = leaf::primitives::LeafAStripRelabel::new(a0.cast());
        unsafe { s.call(err) };
        set_p(s.arg0.cast());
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
    })
}
