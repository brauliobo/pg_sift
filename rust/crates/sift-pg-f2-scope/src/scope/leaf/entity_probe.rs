use super::{host_call, host_run};
use crate::f2::scope::common::Datum;
use crate::host::{pg_mcxt_alloc, pg_pfree};
use crate::scope::exec::run::pg::slot_column;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSlot, HostSnap, PgExprContext, PgNode, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::pg::executor::Slot;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
use sift_pg_sys::pg::ExprState;

#[repr(C)]
#[derive(Debug)]
pub(crate) struct F2sBtreeCtx {
    heap: *mut HostRel,
    uix: *mut c_void,
    close_heap: bool,
    eq: u32,
    slot: *mut c_void,
    null_slot: *mut c_void,
    scan: *mut c_void,
}
pub(crate) fn btree_cursor_open(
    uix_oid: u32,
    f0: bool,
    snap: Option<&HostSnap>,
    rel: Option<&HostRel>,
) -> Result<(Option<ptr::NonNull<F2sBtreeCtx>>, u32), SiftError> {
    let snap_p = snap.map_or(ptr::null_mut(), |s| s.as_ptr());
    let rel_p = rel.map_or(ptr::null_mut(), |r| r.as_ptr());
    unsafe {
        let uix = host_call!(leaf::primitives::IndexOpen::new(uix_oid, 1))?.arg0;
        let eq = host_call!(leaf::primitives::GetOpcode3014::new(14, uix.cast()))?;
        if eq.oid1 == 0 {
            let _cl = leaf::primitives::IndexClose { arg0: uix.cast(), ..Default::default() }.query();
            return Ok((None, eq.oid0));
        }
        let m: *mut F2sBtreeCtx = pg_mcxt_alloc(None, size_of::<F2sBtreeCtx>(), 0, true)?.into_raw().cast();
        let close_heap = !(rel.is_some() && f0);
        let heap = if close_heap {
            let rm = leaf::primitives::RelationGetDescr::new(if !rel_p.is_null() { rel_p.cast() } else { uix.cast() })
                .query();
            host_call!(leaf::primitives::TableOpen::new(rm.oid2, 1))?.arg0
        } else {
            rel_p.cast()
        };
        let sl = host_call!(leaf::custom_scan::TableSlotCreate::new(heap.cast()))?;
        let sc = host_call!(leaf::custom_scan::IndexBeginscan::new(1, heap.cast(), uix.cast(), snap_p.cast()))?;
        let null_slot = if rel.is_none() {
            let ns = leaf::custom_scan::TableSlotCreate::new(heap.cast()).query();
            let _ = leaf::custom_scan::ExecStoreAllNullTuple::new(ns.arg0.cast()).query();
            ns.arg0
        } else {
            ptr::null_mut()
        };
        *m = F2sBtreeCtx {
            heap: heap.cast(),
            uix,
            close_heap,
            eq: eq.oid1,
            slot: sl.arg0.cast(),
            null_slot: null_slot.cast(),
            scan: sc.arg0.cast(),
        };
        Ok((ptr::NonNull::new(m), eq.oid0))
    }
}
pub(crate) fn btree_cursor_probe(r: &F2sBtreeCtx, d0: Datum) -> Result<(&HostSlot, bool), SiftError> {
    let (slot, hit) = unsafe {
        let a = host_call!(leaf::custom_scan::ScanKeyInit::new(r.eq, d0 as u64, r.scan.cast(), r.slot.cast()))?;
        (&*r.slot.cast::<HostSlot>(), a.flag0)
    };
    if hit {
        slot.load()?;
    }
    Ok((slot, hit))
}
pub(crate) fn btree_cursor_eval(
    r: &F2sBtreeCtx,
    f0: bool,
    ec: &PgExprContext,
    es: &mut ExprState,
) -> Result<(Datum, bool), SiftError> {
    let ec_p = ec.as_ptr();
    unsafe {
        let saved = *ec_p.cast::<*mut u8>().add(1);
        let mut se =
            leaf::custom_scan::EcxtScantuple::new(ec_p.cast(), if f0 { r.slot.cast() } else { r.null_slot.cast() });
        se.query();
        let res = host_call!(leaf::custom_scan::ExecEvalExprSwitchContext::new(ptr::from_mut(es).cast(), ec_p.cast()));
        se.arg1 = saved.cast();
        se.invoke(None);
        let ev = res?;
        Ok((ev.value0 as usize, ev.flag0))
    }
}
pub(crate) fn btree_cursor_matches(d0: Datum, slot: &HostSlot, att: i32) -> Result<bool, SiftError> {
    let index = att as usize - 1;
    let Some(value) = slot.value(index)? else { return Ok(false) };
    let at = slot_column(slot, index)?;
    let request = leaf::primitives::DatumImageEq::new(at.size.into(), value as u64, d0 as u64, at.by_value);
    unsafe { host_call!(request) }.map(|eq| eq.flag0)
}
pub(crate) fn btree_cursor_close(bc: ptr::NonNull<F2sBtreeCtx>) {
    unsafe {
        let r = bc.as_ref();
        leaf::custom_scan::IndexEndscan::new(r.scan.cast()).query();
        leaf::custom_scan::ExecDropSingleTupleTableSlot::new(r.slot.cast()).query();
        if !r.null_slot.is_null() {
            leaf::custom_scan::ExecDropSingleTupleTableSlot::new(r.null_slot.cast()).query();
        }
        leaf::primitives::IndexClose::new(0, r.uix.cast()).query();
        if r.close_heap {
            leaf::primitives::TableClose::new(r.heap.cast()).query();
        }
        pg_pfree(bc.as_ptr());
    }
}

pub(crate) fn base_type(i0: i32, i1: i32) -> Result<u32, SiftError> {
    unsafe {
        if i1 == 0 {
            host_call!(leaf::primitives::GetBaseType::new(i0 as u32)).map(|r| r.oid0)
        } else {
            host_call!(leaf::primitives::GetElementType::new(1, i0 as u32)).map(|r| r.oid0)
        }
    }
}
pub(crate) fn make_tuple_slot(desc: &PgTupleDesc) -> Result<*mut HostSlot, SiftError> {
    unsafe { host_call!(leaf::custom_scan::MakeSingleTupleTableSlot::new(desc.as_ptr().cast())) }.map(|r| r.arg0.cast())
}
pub(crate) fn make_expression_context() -> Result<*mut PgExprContext, SiftError> {
    unsafe { host_call!(leaf::custom_scan::CreateStandaloneExprContext::new(true)) }.map(|r| r.arg0.cast())
}
#[inline]
pub(crate) fn drop_tuple_slot(slot: &HostSlot) -> Result<(), SiftError> {
    unsafe { host_run!(leaf::custom_scan::ExecDropSingleTupleTableSlot::new(slot.as_ptr().cast())) }
}
#[inline]
pub(crate) fn free_expression_context(ec: &PgExprContext) {
    let _ = unsafe { leaf::custom_scan::FreeExprContext::new(ec.as_ptr().cast()).query() };
}
#[inline]
pub(crate) fn reset_expression_context(ec: &PgExprContext) {
    let _ = unsafe { leaf::custom_scan::ResetExprContext::new(ec.as_ptr().cast()).query() };
}

pub(crate) fn constant_fields(node: Option<&PgNode>) -> (bool, u32, Datum, bool) {
    let node_p = node.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let u = unsafe {
        let s = leaf::primitives::LeafAStripRelabel::new(node_p).query();
        node_view(s.arg0.as_ref(), false)
    };
    if u.kind == 2 { (true, u.type_id, u.value as usize, u.is_null) } else { (false, 0, 0, true) }
}
pub(crate) fn eval_outer(cx: &PgExprContext, slot: &HostSlot, expr: &c_void) -> Result<Option<Datum>, SiftError> {
    let value = leaf::custom_scan::AggVecPutDatum {
        arg0: cx.as_ptr().cast(),
        arg1: slot.as_ptr().cast(),
        arg2: ptr::from_ref(expr).cast_mut().cast(),
        ..Default::default()
    };
    unsafe { host_call!(value) }.map(|r| (!r.flag0).then_some(r.value0 as Datum))
}
