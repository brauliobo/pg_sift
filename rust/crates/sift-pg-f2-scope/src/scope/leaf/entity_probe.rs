use crate::f2::scope::common::Datum;
use crate::host::{pg_mcxt_alloc, pg_pfree};
use crate::scope::leaf::call_host_init;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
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
    let io = call_host_init(leaf::primitives::IndexOpen::new(uix_oid, 1), |r, e| unsafe { r.call(e) })?;
    let uix = io.arg0;
    let eq = call_host_init(leaf::primitives::GetOpcode3014::new(14, uix.cast()), |r, e| unsafe { r.call(e) })?;
    if eq.oid1 == 0 {
        let _cl = unsafe { leaf::primitives::IndexClose { arg0: uix.cast(), ..Default::default() }.query() };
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
            leaf::primitives::RelationGetDescr::new(if !p0.is_null() { p0.cast() } else { uix.cast() }).query()
        };
        call_host_init(leaf::primitives::TableOpen::new(rm.oid2, 1), |r, e| unsafe { r.call(e) })?.arg0
    } else {
        p0.cast()
    };
    let sl = call_host_init(leaf::custom_scan::TableSlotCreate::new(heap.cast()), |r, e| unsafe { r.call(e) })?;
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
pub(crate) unsafe fn btree_cursor_probe(ctx_io: *mut *mut u8, d0: Datum) -> Result<(*mut u8, bool), SiftError> {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() { ptr::null_mut() } else { unsafe { (*ctx_io).cast() } };
    let r = unsafe { &*bc };
    let a = call_host_init(
        leaf::custom_scan::ScanKeyInit::new(r.eq, d0 as u64, r.scan.cast(), r.slot.cast()),
        |req, e| unsafe { req.call(e) },
    )?;
    if a.flag0 {
        call_host_init(leaf::custom_scan::SlotGetallattrs::new(r.slot.cast()), |req, e| unsafe { req.call(e) })?;
    }
    Ok((r.slot.cast(), a.flag0))
}
pub(crate) unsafe fn btree_cursor_eval(
    ctx_io: *mut *mut u8,
    f0: bool,
    ec: *mut u8,
    p0: *mut u8,
) -> Result<(Datum, bool), SiftError> {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() { ptr::null_mut() } else { unsafe { (*ctx_io).cast() } };
    let r = unsafe { &*bc };
    let saved = unsafe { *ec.cast::<*mut u8>().add(1) };
    let mut se = leaf::custom_scan::EcxtScantuple::new(ec.cast(), if f0 { r.slot.cast() } else { r.null_slot.cast() });
    unsafe { se.query() };
    let res =
        call_host_init(leaf::custom_scan::ExecEvalExprSwitchContext::new(p0.cast(), ec.cast()), |req, e| unsafe {
            req.call(e)
        });
    se.arg1 = saved.cast();
    unsafe { se.call(ptr::null_mut()) };
    let ev = res?;
    Ok((ev.value0 as usize, ev.flag0))
}
pub(crate) unsafe fn btree_cursor_matches(
    d0: Datum,
    slot: &mut sift_abi::HostSlot,
    att: i32,
) -> Result<bool, SiftError> {
    let ga =
        call_host_init(leaf::custom_scan::SlotGetattr::new(att, core::ptr::from_mut(slot).cast()), |req, e| unsafe {
            req.call(e)
        })?;
    if ga.flag0 {
        return Ok(false);
    }
    let at = unsafe { leaf::primitives::TupleDescAttr::new(9, att, ga.arg1).query() };
    call_host_init(leaf::primitives::DatumImageEq::new(at.index1, ga.value0, d0 as u64, at.flag0), |req, e| unsafe {
        req.call(e)
    })
    .map(|eq| eq.flag0)
}
pub(crate) unsafe fn btree_cursor_close(ctx_io: *mut *mut u8) {
    let bc: *mut F2sBtreeCtx = if ctx_io.is_null() { ptr::null_mut() } else { unsafe { (*ctx_io).cast() } };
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

pub(crate) fn base_type(i0: i32, i1: i32) -> Result<u32, SiftError> {
    if i1 == 0 {
        call_host_init(leaf::primitives::GetBaseType::new(i0 as u32), |r, e| unsafe { r.call(e) }).map(|r| r.oid0)
    } else {
        call_host_init(leaf::primitives::GetElementType::new(1, i0 as u32), |r, e| unsafe { r.call(e) }).map(|r| r.oid0)
    }
}
pub(crate) unsafe fn make_tuple_slot(a0: *mut u8) -> Result<*mut u8, SiftError> {
    call_host_init(leaf::custom_scan::MakeSingleTupleTableSlot::new(a0.cast()), |r, e| unsafe { r.call(e) })
        .map(|r| r.arg0.cast())
}
pub(crate) unsafe fn make_expression_context() -> Result<*mut u8, SiftError> {
    call_host_init(leaf::custom_scan::CreateStandaloneExprContext::new(true), |r, e| unsafe { r.call(e) })
        .map(|r| r.arg0.cast())
}
#[inline]
pub(crate) unsafe fn drop_tuple_slot(a0: *mut u8) -> Result<(), SiftError> {
    call_host_init(leaf::custom_scan::ExecDropSingleTupleTableSlot::new(a0.cast()), |r, e| unsafe { r.call(e) })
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
/// The value of an expression over the outer row in `slot`.
pub(crate) unsafe fn eval_outer(cx: *mut u8, slot: *mut u8, expr: *mut u8) -> Result<Option<Datum>, SiftError> {
    let value = leaf::custom_scan::AggVecPutDatum {
        arg0: cx.cast(),
        arg1: slot.cast(),
        arg2: expr.cast(),
        ..Default::default()
    };
    call_host_init(value, |r, e| unsafe { r.call(e) }).map(|r| (!r.flag0).then_some(r.value0 as Datum))
}
pub(crate) unsafe fn constant_fields(a0: *mut u8) -> (bool, u32, Datum, bool) {
    let s = unsafe { leaf::primitives::LeafAStripRelabel::new(a0.cast()).query() };
    let u = unsafe { node_view(s.arg0, false) };
    let is_c = u.kind == 2;
    if is_c { (true, u.type_id, u.value as usize, u.is_null) } else { (false, 0, 0, true) }
}
