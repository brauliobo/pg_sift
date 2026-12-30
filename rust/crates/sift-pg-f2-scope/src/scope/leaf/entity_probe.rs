use crate::f2::scope::common::Datum;
use crate::host::{pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_pfree};
use crate::scope::leaf::call_host_init;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_host::SiftError;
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
    uix_oid: u32,
    f0: bool,
    snap: *mut sift_abi::HostSnap,
    p0: *mut u8,
) -> Result<(*mut u8, u32, bool), SiftError> {
    let io = call_host_init(
        leaf::primitives::IndexOpen::new(uix_oid, 1),
        |r, e| unsafe { r.call(e) },
    )?;
    let uix = io.arg0;
    let eq = call_host_init(
        leaf::primitives::GetOpcode3014::new(14, uix.cast()),
        |r, e| unsafe { r.call(e) },
    )?;
    if eq.oid1 == 0 {
        let _cl = unsafe {
            leaf::primitives::IndexClose {
                arg0: uix.cast(),
                ..Default::default()
            }
            .query()
        };
        return Ok((ptr::null_mut(), eq.oid0, false));
    }
    let m: *mut F2sBtreeCtx = call_host_init(ptr::null_mut(), |out, err| {
        let p = unsafe { pg_mcxt_alloc(ptr::null_mut(), size_of::<F2sBtreeCtx>(), 0, true, err) };
        if p.is_null() {
            SiftStatus::ErrOom
        } else {
            *out = p.cast();
            SiftStatus::Ok
        }
    })?;
    let close_heap = !(!p0.is_null() && f0);
    let heap = if close_heap {
        let rm = unsafe {
            leaf::primitives::RelationGetDescr::new(if !p0.is_null() {
                p0.cast()
            } else {
                uix.cast()
            })
            .query()
        };
        call_host_init(
            leaf::primitives::TableOpen::new(rm.oid2, 1),
            |r, e| unsafe { r.call(e) },
        )?
        .arg0
    } else {
        p0.cast()
    };
    let sl = call_host_init(
        leaf::custom_scan::TableSlotCreate::new(heap.cast()),
        |r, e| unsafe { r.call(e) },
    )?;
    let sc = call_host_init(
        leaf::custom_scan::IndexBeginscan::new(1, heap.cast(), uix.cast(), snap.cast()),
        |r, e| unsafe { r.call(e) },
    )?;
    let null_slot = if p0.is_null() {
        let ns = unsafe { leaf::custom_scan::TableSlotCreate::new(heap.cast()).query() };
        let _ = unsafe { leaf::custom_scan::ExecStoreAllNullTuple::new(ns.arg0.cast()).query() };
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
    }
    Ok((m.cast(), eq.oid0, true))
}
pub(crate) unsafe fn btree_cursor_probe(
    ctx_io: *mut *mut u8,
    d0: Datum,
) -> Result<(*mut u8, bool), SiftError> {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*ctx_io).cast() }
    };
    let r = unsafe { &*bc };
    let a = call_host_init(
        leaf::custom_scan::ScanKeyInit::new(r.eq, d0 as u64, r.scan.cast(), r.slot.cast()),
        |req, e| unsafe { req.call(e) },
    )?;
    if a.flag0 {
        call_host_init(
            leaf::custom_scan::SlotGetallattrs::new(r.slot.cast()),
            |req, e| unsafe { req.call(e) },
        )?;
    }
    Ok((r.slot.cast(), a.flag0))
}
pub(crate) unsafe fn btree_cursor_eval(
    ctx_io: *mut *mut u8,
    f0: bool,
    ec: *mut u8,
    p0: *mut u8,
) -> Result<(Datum, bool), SiftError> {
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
    unsafe { se.query() };
    let res = call_host_init(
        leaf::custom_scan::ExecEvalExprSwitchContext::new(p0.cast(), ec.cast()),
        |req, e| unsafe { req.call(e) },
    );
    se.arg1 = saved.cast();
    unsafe { se.call(ptr::null_mut()) };
    let ev = res?;
    Ok((ev.value0 as usize, ev.flag0))
}
pub(crate) unsafe fn btree_cursor_matches(
    d0: Datum,
    p0: *mut u8,
    p1: *mut u8,
) -> Result<bool, SiftError> {
    let att = p1 as isize as i32;
    let ga = call_host_init(
        leaf::custom_scan::SlotGetattr::new(att, p0.cast()),
        |req, e| unsafe { req.call(e) },
    )?;
    if ga.flag0 {
        return Ok(false);
    }
    let at = unsafe { leaf::primitives::TupleDescAttr::new(9, att, ga.arg1).query() };
    call_host_init(
        leaf::primitives::DatumImageEq::new(at.index1, ga.value0, d0 as u64, at.flag0),
        |req, e| unsafe { req.call(e) },
    )
    .map(|eq| eq.flag0)
}
pub(crate) unsafe fn btree_cursor_close(ctx_io: *mut *mut u8) {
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
}

#[inline]
pub(crate) unsafe fn index_store_pointer(a0: *mut u8) -> Result<*mut u8, SiftError> {
    let mut a = leaf::primitives::F2StoreOpen223::default();
    a.arg0 = a0.cast();
    call_host_init(a, |r, e| unsafe { r.call(e) }).map(|r| r.arg0.cast())
}
#[inline]
pub(crate) unsafe fn scope_readiness(a0: *mut u8, b0: *mut u8) -> Result<i64, SiftError> {
    call_host_init(0i64, |value, err| unsafe {
        leaf::custom_scan::scope_readiness(a0.cast(), b0.cast(), value, err)
    })
}
pub(crate) unsafe fn base_type(i0: i32, i1: i32) -> Result<u32, SiftError> {
    if i1 == 0 {
        call_host_init(
            leaf::primitives::GetBaseType::new(i0 as u32),
            |r, e| unsafe { r.call(e) },
        )
        .map(|r| r.oid0)
    } else {
        call_host_init(
            leaf::primitives::GetElementType::new(1, i0 as u32),
            |r, e| unsafe { r.call(e) },
        )
        .map(|r| r.oid0)
    }
}
pub(crate) unsafe fn clause_text_equality(
    a0: *mut u8,
    i0: i32,
) -> Result<Option<(*mut u8, i64)>, SiftError> {
    let a9 = unsafe {
        leaf::preaggregate::AggSpecNvec::new(
            9,
            ptr::null_mut::<c_void>(),
            ptr::null_mut::<c_void>().cast(),
            a0.cast(),
        )
        .query()
    };
    let mut cl_buf = vec![0u8; a9.value0 as usize];
    let ba = call_host_init(
        leaf::preaggregate::AggClauseBind::new(
            unsafe { pg_list_nth(a9.arg1.cast(), i0 - 1).cast() },
            a0.cast(),
            cl_buf.as_mut_ptr().cast(),
        ),
        |r, e| unsafe { r.call(e) },
    )?;
    if !ba.flag0 {
        return Ok(None);
    }
    let pi = unsafe {
        leaf::preaggregate::Kind {
            oid0: 1,
            index0: 2,
            arg0: cl_buf.as_mut_ptr().cast(),
            ..Default::default()
        }
        .query()
    };
    if pi.index0 == 1 && pi.oid0 == 0 && pi.oid1 == 2 {
        Ok(Some((pi.arg1.cast(), i64::from(pi.oid3))))
    } else {
        Ok(None)
    }
}
pub(crate) unsafe fn bind_index_quals(
    a0: *mut u8,
    b0: *mut u8,
    d0: *mut u8,
    i0: i32,
    p_arr: *mut *mut u8,
) -> Result<(i64, bool), SiftError> {
    let ispec = unsafe { &*d0.cast::<crate::shared::CSiftAggSpec>() };
    let ext = unsafe { &*ispec.ext };
    let mut where_l = ext.r#where;
    let indpred = unsafe { *p_arr.add(2) };
    if !indpred.is_null() {
        let mp = call_host_init(
            leaf::custom_scan::MakeAttrmap::new(a0.cast(), b0.cast(), indpred.cast()),
            |r, e| unsafe { r.call(e) },
        )?;
        let pred = mp.arg0;
        let mut rest: *mut u8 = ptr::null_mut();
        let nw = unsafe { pg_list_len(where_l.cast()) };
        for idx in 0..nw {
            let q = unsafe { pg_list_nth(where_l.cast(), idx) };
            let imp = call_host_init(
                leaf::primitives::PredicateImpliedBy::new(true, q.cast(), pred.cast()),
                |r, e| unsafe { r.call(e) },
            )?;
            if !imp.flag0 {
                let ap = unsafe { leaf::primitives::Lappend::new(rest.cast(), q).query() };
                rest = ap.arg0.cast();
            }
        }
        where_l = rest.cast();
    }
    let sm = unsafe { leaf::primitives::F2StoreOpen::new(a0.cast(), true).query() };
    let r = crate::f2::scope::unnest::run::abi::CUnLeaves {
        schema: sm.arg1.cast(),
        first: sm.arg2.cast(),
        key_leaf: sm.arg4.cast(),
    };
    let mut qstate = 0u32;
    let mut npo = 0i32;
    unsafe {
        crate::f2::scope::unnest::where_eval::sift_rs_unnest_parse_quals(
            a0.cast(),
            &r,
            where_l.cast(),
            (*p_arr.add(3)).cast(),
            i0,
            p_arr.cast(),
            &mut npo,
            &mut qstate,
        )?;
    }
    let mut ok = qstate == crate::f2::scope::unnest::run::abi::UN_QUALS_EXACT;
    let vq = if ok && !ispec.vqual.is_null() {
        let mut offer: crate::shared::CSiftF2GranOffer = FromZeros::new_zeroed();
        offer.rel = a0.cast();
        offer.schema = sm.arg1.cast();
        let mut eb = SiftErrBuf::uninit_header();
        unsafe { crate::host::vqual_compile_inner(d0.cast(), &raw const offer, eb.as_mut_ptr()) }
    } else {
        ptr::null_mut()
    };
    unsafe { *p_arr.add(1) = vq.cast() };
    ok = ok && (ispec.vqual.is_null() || !vq.is_null());
    Ok((i64::from(npo), ok))
}
pub(crate) unsafe fn storage_read_step(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    i0: i32,
    i1: i32,
) -> Result<bool, SiftError> {
    call_host_init(
        leaf::custom_scan::HorizonVacuumReadBegin::new(i0, i1, a0.cast(), b0.cast(), c0.cast()),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.flag0)
}
pub(crate) unsafe fn make_tuple_slot(a0: *mut u8) -> Result<*mut u8, SiftError> {
    call_host_init(
        leaf::custom_scan::MakeSingleTupleTableSlot::new(a0.cast()),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.arg0.cast())
}
pub(crate) unsafe fn make_expression_context() -> Result<*mut u8, SiftError> {
    call_host_init(
        leaf::custom_scan::CreateStandaloneExprContext::new(true),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.arg0.cast())
}
#[inline]
pub(crate) unsafe fn drop_tuple_slot(a0: *mut u8) -> Result<(), SiftError> {
    call_host_init(
        leaf::custom_scan::ExecDropSingleTupleTableSlot::new(a0.cast()),
        |r, e| unsafe { r.call(e) },
    )
    .map(drop)
}
#[inline]
pub(crate) unsafe fn free_expression_context(a0: *mut u8) {
    let _ = unsafe { leaf::custom_scan::FreeExprContext::new(a0.cast()).query() };
}
#[inline]
pub(crate) unsafe fn reset_expression_context(a0: *mut u8) {
    let _ = unsafe { leaf::custom_scan::ResetExprContext::new(a0.cast()).query() };
}

pub(crate) unsafe fn slot_step(a0: *mut u8, i0: i32, i1: i32, k0: i64) -> Result<(), SiftError> {
    if i0 < 0 {
        unsafe {
            leaf::custom_scan::ExecClearTuple::new(a0.cast()).query();
            let sl = leaf::custom_scan::TtsValues::new(21, a0.cast()).query();
            let n = sl.index0 as usize;
            sift_pg_base::guard::opt_slice_mut(sl.arg1.cast::<u8>(), n).fill(1);
            {
                let ptr: *mut Datum = sl.arg0.cast();
                sift_pg_base::guard::opt_slice_mut(ptr, n)
            }
            .fill(0);
        }
        Ok(())
    } else if i1 != 0 {
        let mut a = leaf::custom_scan::ExecStoreVirtualTuple::default();
        a.arg0 = a0.cast();
        call_host_init(a, |r, e| unsafe { r.call(e) }).map(drop)
    } else {
        unsafe {
            let sl = leaf::custom_scan::TtsValues::new(21, a0.cast()).query();
            *sl.arg1.cast::<bool>().add(i0 as usize) = false;
            *sl.arg0.cast::<Datum>().add(i0 as usize) = k0 as usize;
        }
        Ok(())
    }
}
pub(crate) unsafe fn spine_next_group(
    a0: *mut u8,
    b0: *mut u8,
    i0: i32,
) -> Result<*mut u8, SiftError> {
    call_host_init(
        leaf::custom_scan::TwoHashProbe::new(i0, a0.cast(), b0.cast()),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.arg0.cast())
}
#[inline]
pub(crate) unsafe fn fold_group_batch(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), SiftError> {
    call_host_init(
        leaf::custom_scan::AggGroupUpdateDistCells::new(
            i0,
            false,
            a0.cast(),
            b0.cast(),
            c0.cast(),
            d0.cast(),
        ),
        |r, e| unsafe { r.call(e) },
    )
    .map(drop)
}
#[inline]
pub(crate) unsafe fn fold_distinct_batch(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), SiftError> {
    call_host_init(
        leaf::custom_scan::AggGroupUpdateDistCells::new(
            i0,
            true,
            a0.cast(),
            b0.cast(),
            c0.cast(),
            d0.cast(),
        ),
        |r, e| unsafe { r.call(e) },
    )
    .map(drop)
}
#[inline]
pub(crate) unsafe fn spine_key_value(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), SiftError> {
    call_host_init(
        leaf::custom_scan::AggVecPutDatum {
            index1: i0,
            arg0: a0.cast(),
            arg1: b0.cast(),
            arg2: c0.cast(),
            arg3: d0.cast(),
            ..Default::default()
        },
        |r, e| unsafe { r.call(e) },
    )
    .map(drop)
}
pub(crate) unsafe fn load_scope_config(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    i0: i32,
) -> Result<(), SiftError> {
    crate::call_host_ptr(|err| unsafe {
        leaf::custom_scan::scope_storage_config(a0.cast(), b0.cast(), c0.cast(), d0.cast(), i0, err)
    })
}
#[inline]
pub(crate) unsafe fn pair_layout_supported(a0: *mut u8, b0: *mut u8) -> Result<bool, SiftError> {
    call_host_init(false, |yes, err| unsafe {
        leaf::custom_scan::scope_lists_possible(a0.cast(), b0.cast(), yes, err)
    })
}
#[inline]
pub(crate) unsafe fn element_leaf_supported(a0: *mut u8, i0: i32) -> Result<bool, SiftError> {
    call_host_init(false, |yes, err| unsafe {
        leaf::custom_scan::scope_list_value(a0.cast(), i0, yes, err)
    })
}
#[inline]
pub(crate) unsafe fn excluded_column_supported(
    a0: *mut u8,
    i0: i32,
    i1: i32,
) -> Result<bool, SiftError> {
    call_host_init(false, |yes, err| unsafe {
        leaf::custom_scan::scope_exclusion(a0.cast(), i0, i1, yes, err)
    })
}
pub(crate) unsafe fn star_dimension_pointer(a0: *mut u8, i0: i32) -> Result<*mut u8, SiftError> {
    call_host_init(
        leaf::preaggregate::AggStarDimTry::new(i0, a0.cast()),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.arg0.cast())
}
#[inline]
pub(crate) unsafe fn dimension_predicates_match(
    a0: *mut u8,
    i0: i32,
    i1: i32,
    k0: i64,
) -> Result<bool, SiftError> {
    call_host_init(false, |yes, err| unsafe {
        leaf::custom_scan::scope_payload_equal(a0.cast(), k0, i0, i1, yes, err)
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) scope_member_set(scope: *mut u8, members: *mut u8, key: i64) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { leaf::custom_scan::scope_key_members(scope.cast(), members.cast(), &mut { key }, err) });
}
pub(crate) unsafe fn constant_fields(a0: *mut u8) -> (bool, u32, Datum, bool) {
    let s = unsafe { leaf::primitives::LeafAStripRelabel::new(a0.cast()).query() };
    let u = unsafe { node_view(s.arg0, false) };
    let is_c = u.kind == 2;
    if is_c {
        (true, u.type_id, u.value as usize, u.is_null)
    } else {
        (false, 0, 0, true)
    }
}
