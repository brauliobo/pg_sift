use crate::hooks::pg_fields;
use sift_abi::PgList;
use sift_pg_agg_abi::pwt_pg_leaves;
use sift_pg_agg_exec::abi::pg_sys;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::crt::host_cb as native_ast;
#[cfg(feature = "host-pg")]
pub mod callbacks;
#[cfg(feature = "host-pg")]
pub mod col_scan;
#[cfg(feature = "host-pg")]
pub mod datum;
#[cfg(feature = "host-pg")]
pub mod direct;
#[cfg(feature = "host-pg")]
pub mod driver;
#[cfg(feature = "host-pg")]
pub mod explain;
#[cfg(feature = "host-pg")]
pub mod explain_parallel;
#[cfg(feature = "host-pg")]
pub mod explain_stats;
#[cfg(feature = "host-pg")]
pub mod gpu;
#[cfg(feature = "host-pg")]
pub mod misc;
#[cfg(feature = "host-pg")]
pub mod pipe;
#[cfg(feature = "host-pg")]
pub mod scan;
pub(crate) mod snapshot;
#[cfg(feature = "host-pg")]
pub mod stream;
use self::ca::Request;
pub use crate::abi::consts::{
    RECORDOID, SAGG_SRC_ATTR, SIFT_STAR_MAX_DIMS, SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVD_PG_EXPR,
};
use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
pub use crate::plan::consts::{
    DEFAULT_COLLATION_OID, FIRST_NORMAL_OBJECT_ID, PG_CATALOG_NAMESPACE,
    SIFT_AGG_SCALE_DATUM_ATTNO as SIFT_AGG_SCALE_DATUM,
};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
pub use sift_abi::agg::DERIVE_EXTRACT as SVD_EXTRACT;
pub use sift_abi::agg::{
    SAGG_AVG, SAGG_C_TEXT, SAGG_COUNT_ROWS, SAGG_SUM, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT,
    SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
    SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub use sift_abi::ffi::CSiftInterval16;
pub use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::{BITOID, MONEY_OID as CASHOID, RECORDARRAYOID, VARBITOID};
pub use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::sift_host_mcxt_register_cb;
pub use sift_pg_agg_exec::consts::{SIFT_AGG_MAX_KEYS, SSO_SCAN};
use std::ffi::CString;
pub(crate) mod ca;
pub fn reset_expr(ctx: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { pwt_pg_leaves::c_try(|| pg_sys::sift_plan_reset(ctx.cast())) }
}
pub fn clear_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe { pwt_pg_leaves::c_try(|| sift_pg_agg_abi::externs::sift_tgv_clear_slot(slot)) }
}
#[inline]
pub fn hbytes_put(
    buf: *mut sift_abi::PgNode,
    src: *const sift_abi::PgNode,
    len: u32,
) -> Result<(), SiftError> {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 15;
    a.index0 = 2;
    a.arg0 = buf;
    a.arg1 = src.cast_mut();
    a.oid1 = len;
    a.execute()
}
#[inline]
pub fn nlp_param(nlp: *mut sift_abi::PgNode) -> Result<(i32, *mut sift_abi::PgNode), SiftError> {
    let mut pa = ca::Append::default();
    pa.oid0 = 5;
    pa.flag1 = true;
    pa.arg3 = nlp;
    pa.execute()?;
    Ok((pa.index0, pa.arg2))
}
#[inline]
pub fn exec_slot_meta(
    node: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    scan_slot: *mut sift_abi::HostSlot,
    ec: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut meta = ca::Slot::default();
    meta.arg0 = node;
    meta.arg1 = estate.cast();
    meta.arg2 = scan_slot.cast();
    meta.arg3 = ec;
    meta.execute()?;
    Ok((meta.arg4, meta.arg5, meta.arg6))
}
#[inline]
pub fn rs_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    unsafe { pg_global::result(f) };
}
#[inline]
pub fn rs_out<T: Copy + Default, F: FnOnce() -> Result<T, SiftError>>(f: F) -> T {
    let mut out = T::default();
    unsafe {
        pg_global::result(|| {
            out = f()?;
            Ok(())
        });
    }
    out
}
#[inline]
pub fn pg_alloc_cx(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut eb = SiftErrBuf::default();
    let sz = bytes.max(1);
    let ptr = unsafe { sift_host_alloc(cx, ptr::null_mut(), sz, align, zero, &mut eb) };
    if ptr.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr.cast())
}
#[inline]
pub fn pg_realloc(
    ptr: *mut sift_abi::PgNode,
    new_bytes: usize,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut eb = SiftErrBuf::default();
    let out = unsafe { sift_host_realloc(ptr.cast(), ptr::null_mut(), new_bytes.max(1), &mut eb) };
    if out.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(out.cast())
}
#[inline]
pub fn pg_free(ptr: *mut sift_abi::PgNode) {
    if !ptr.is_null() {
        unsafe { sift_host_free(ptr) };
    }
}
pub fn pg_strdup_cx(cx: *mut sift_abi::HostMemCtx, s: &str) -> Result<*mut c_char, SiftError> {
    let n = s.len();
    let p = pg_alloc_cx(cx, n + 1, 1, false)?.cast::<u8>();
    unsafe {
        if n > 0 {
            ptr::copy_nonoverlapping(s.as_ptr(), p, n);
        }
        *p.add(n) = 0;
    }
    Ok(p.cast::<c_char>())
}
#[inline]
pub fn pg_mcxt_register(
    cx: *mut sift_abi::HostMemCtx,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_host_mcxt_register_cb(cx, cb, arg.cast())) }
}
#[repr(C)]
#[derive(Debug)]
pub struct OwnedSlot {
    pub ptr: *mut c_void,
    pub drop_fn: unsafe extern "C" fn(*mut c_void),
}
unsafe extern "C" fn owned_slot_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let slot = &mut *arg.cast::<OwnedSlot>();
        let p = slot.ptr;
        slot.ptr = ptr::null_mut();
        if !p.is_null() {
            (slot.drop_fn)(p);
        }
    }
}
pub fn own_in_cx(
    cx: *mut sift_abi::HostMemCtx,
    ptr: *mut sift_abi::PgNode,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut OwnedSlot, SiftError> {
    unsafe {
        let slot = pg_alloc_cx(cx, size_of::<OwnedSlot>(), align_of::<OwnedSlot>(), false)?
            .cast::<OwnedSlot>();
        *slot = OwnedSlot {
            ptr: ptr.cast(),
            drop_fn,
        };
        if let Err(e) = pg_mcxt_register(cx, owned_slot_cb, slot.cast()) {
            drop_fn(ptr.cast());
            return Err(e);
        }
        Ok(slot)
    }
}
pub unsafe fn owned_drop(slot: *mut OwnedSlot) {
    unsafe {
        if slot.is_null() {
            return;
        }
        let s = &mut *slot;
        let p = s.ptr;
        s.ptr = ptr::null_mut();
        if !p.is_null() {
            (s.drop_fn)(p);
        }
    }
}
pub fn pg_mcxt_create(
    kind: u32,
    parent: *mut sift_abi::HostMemCtx,
    name: &'static CStr,
) -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    let mut a = ca::Allocate::default();
    a.oid0 = kind;
    a.arg0 = parent.cast();
    a.arg2 = name.as_ptr().cast_mut().cast();
    a.execute()?;
    Ok(a.arg1.cast())
}
#[inline]
pub fn base_type(typid: u32) -> Result<u32, SiftError> {
    if typid >= FIRST_NORMAL_OBJECT_ID {
        Ok(native_ast::base_type(u32::from(typid))? as u32)
    } else {
        Ok(typid)
    }
}
#[inline]
pub fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    Ok(native_ast::byte_equal(u32::from(collid))? != 0)
}
pub use crate::hooks::sift_r3_sp_agg_class as agg_class;
#[inline]
pub(crate) fn pg_gucs() -> Result<ca::Budgets, SiftError> {
    let mut a = ca::Budgets::default();
    a.execute()?;
    Ok(a)
}
#[inline]
pub fn pg_list_len(list: *const PgList) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    Ok(pg_fields::length(list as *const _) as usize)
}
#[inline]
pub fn pg_list_nth(list: *const PgList, idx: usize) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg_fields::nth(list as *const _, idx as i64))
}
#[inline]
pub fn pg_list_nth_int(list: *const PgList, idx: usize) -> Result<i32, SiftError> {
    let mut a = ca::ListNumber::default();
    a.arg0 = list.cast_mut().cast();
    a.index0 = idx as i32;
    a.execute()?;
    Ok(a.value0 as i32)
}
#[inline]
pub fn pg_list_nth_oid(list: *const PgList, idx: usize) -> Result<u32, SiftError> {
    let mut a = ca::ListNumber::default();
    a.arg0 = list.cast_mut().cast();
    a.index0 = idx as i32;
    a.flag0 = true;
    a.execute()?;
    Ok(a.value0 as u32)
}
#[inline]
pub fn pg_lappend(
    list: *mut PgList,
    elem: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = list.cast();
    a.arg2 = elem;
    a.execute()?;
    Ok(a.arg1)
}
#[inline]
pub fn pg_lappend_int(list: *mut PgList, v: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = list.cast();
    a.index0 = v;
    a.flag2 = true;
    a.execute()?;
    Ok(a.arg1)
}
#[inline]
pub fn pg_lappend_oid(list: *mut PgList, oid: u32) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = list.cast();
    a.oid1 = oid;
    a.flag1 = true;
    a.execute()?;
    Ok(a.arg1)
}
#[inline]
pub fn pg_list_make2(
    x: *mut sift_abi::PgNode,
    y: *mut sift_abi::PgNode,
) -> Result<*mut PgList, SiftError> {
    let mut a = ca::List::default();
    a.index1 = 1;
    a.arg0 = x;
    a.arg2 = y;
    a.execute()?;
    Ok(a.arg1.cast())
}
#[inline]
pub fn pg_list_copy(list: *const PgList) -> Result<*mut PgList, SiftError> {
    let mut a = ca::List::default();
    a.index1 = 3;
    a.arg0 = list.cast_mut().cast();
    a.execute()?;
    Ok(a.arg1.cast())
}
#[inline]
pub fn pg_list_concat(l1: *mut PgList, l2: *mut PgList) -> Result<*mut PgList, SiftError> {
    let mut a = ca::List::default();
    a.index1 = 4;
    a.arg0 = l1.cast();
    a.arg2 = l2.cast();
    a.execute()?;
    Ok(a.arg1.cast())
}
#[inline]
pub fn pg_list_free(list: *mut PgList) -> Result<(), SiftError> {
    if !list.is_null() {
        let mut a = ca::List::default();
        a.index1 = 5;
        a.arg0 = list.cast();
        a.execute()?;
    }
    Ok(())
}
#[inline]
pub fn pg_bms_add(
    bms: *mut sift_abi::PgBitmapset,
    x: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = bms.cast();
    a.index0 = x;
    a.flag0 = true;
    a.execute()?;
    Ok(a.arg1)
}
#[inline]
pub fn pg_bms_free(bms: *mut sift_abi::PgBitmapset) -> Result<(), SiftError> {
    if !bms.is_null() {
        let mut a = ca::List::default();
        a.index1 = 6;
        a.arg0 = bms.cast();
        a.execute()?;
    }
    Ok(())
}
#[inline]
pub fn pg_bms_next(bms: *const sift_abi::PgBitmapset, prev: i32) -> Result<i32, SiftError> {
    if bms.is_null() {
        return Ok(-1);
    }
    let mut a = ca::Members::default();
    a.arg0 = bms.cast_mut().cast();
    a.index0 = prev;
    a.execute()?;
    Ok(a.index1)
}
#[inline]
pub fn pg_bms_subset(
    sub: *const sift_abi::PgNode,
    sup: *const sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let mut a = ca::Members::default();
    a.flag0 = true;
    a.arg0 = sub.cast_mut();
    a.arg1 = sup.cast_mut().cast();
    a.execute()?;
    Ok(a.index1 != 0)
}
#[inline]
pub fn cstring_lossy(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| {
        CString::new(s.replace('\0', " ")).unwrap_or_else(|_| CString::default())
    })
}
pub fn arm_state(
    state: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let s = snapshot::plan_state(state, false)?;
    Ok((s.outer, s.plan))
}
pub fn arm_scan(state: *mut sift_abi::PgNode) -> Result<(u32, *mut sift_abi::PgNode), SiftError> {
    let s = snapshot::scan_state(state, ptr::null_mut())?;
    Ok((s.kind, s.child_or_index))
}
pub fn arm_tree(plan: *mut sift_abi::PgNode) -> Result<(bool, *mut sift_abi::PgNode), SiftError> {
    let s = snapshot::plan_tree(plan, ptr::null_mut())?;
    Ok((s.sort_or_gather, s.quals))
}
pub fn arm_details(plan: *mut sift_abi::PgNode) -> Result<(u32, u32, bool), SiftError> {
    let s = snapshot::plan_details(plan)?;
    Ok((s.kind, s.subtype, s.aggregate))
}
pub fn group_sort_ref(clause: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
    Ok(ca::Sortref {
        oid0: 3,
        arg1: clause,
        ..Default::default()
    }
    .run()?
    .oid2)
}
pub fn scan_plan_qual(
    state: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let s = snapshot::scan_node(state)?;
    Ok((s.plan, s.arg6))
}
pub fn dimension_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
) -> Result<*mut sift_abi::handles::Path, SiftError> {
    let rel: *mut sift_abi::PgNode = rel.cast();
    Ok(ca::Paths {
        arg0: root.cast(),
        arg4: rel,
        ..Default::default()
    }
    .run()?
    .arg2
    .cast())
}
pub fn projection_context(
    expr_context: *mut sift_abi::PgExprContext,
    slot: *mut sift_abi::PgNode,
    projection: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(ca::Slot {
        arg1: expr_context.cast(),
        arg2: slot,
        arg3: projection,
        ..Default::default()
    }
    .run()?
    .arg6)
}
