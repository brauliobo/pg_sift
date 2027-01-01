pub(crate) use crate::abi::sift_types::CSiftTblScanState;
pub(crate) use crate::pg::externs::MemoryContextMemAllocated;
use crate::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
pub(crate) use crate::store::abi::sift_dir_version;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::PgMemCtx;
pub(crate) use sift_pg_table::types::sift_host_mcxt_register_cb;
unsafe extern "C" {
    static XactIsoLevel: c_int;
    pub(crate) fn sift_f1_pg_off() -> *const usize;
}
#[inline]
pub(crate) fn pg_off(idx: usize) -> usize {
    unsafe { *sift_f1_pg_off().add(idx) }
}
#[inline]
pub(crate) fn isolation_is_serializable() -> bool {
    unsafe { XactIsoLevel == 3 }
}
#[inline]
pub unsafe fn isolation_uses_xact_snapshot() -> bool {
    unsafe { XactIsoLevel >= 2 }
}
#[inline]
pub unsafe fn tupdesc_attr(d: *const c_void, idx: usize) -> *mut u8 {
    unsafe {
        let natts = rd_at::<c_int>(d, 0).max(0) as usize;
        d.cast::<u8>().add(pg_off(9) + natts * pg_off(10) + idx * pg_off(11)).cast_mut()
    }
}
pub(crate) use sift_pg_base::pg::mcxt::{mcxt_create_small, mcxt_create_small_here};
#[inline]
pub(crate) fn window_mcxt() -> Result<PgMemCtx<'static>, SiftError> {
    let cx = crate::table::f2::pg::window_context(ptr::null_mut())?;
    // SAFETY: `window_context` allocates a fresh owned memory context under `CurrentMemoryContext`.
    unsafe { PgMemCtx::from_owned(cx.cast()) }.ok_or_else(|| SiftError::invariant("no memory context"))
}
#[inline]
pub(crate) fn default_mcxt() -> Result<PgMemCtx<'static>, SiftError> {
    let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
    // SAFETY: `alloc_context` allocates a fresh owned memory context under `CurrentMemoryContext`.
    unsafe { PgMemCtx::from_owned(cx.cast()) }.ok_or_else(|| SiftError::invariant("no memory context"))
}
#[inline]
pub(crate) fn small_mcxt(name: &'static CStr) -> Result<PgMemCtx<'static>, SiftError> {
    let cx = mcxt_create_small_here(name)?;
    // SAFETY: `mcxt_create_small_here` allocates a fresh owned memory context under `CurrentMemoryContext`.
    unsafe { PgMemCtx::from_owned(cx) }.ok_or_else(|| SiftError::invariant("no memory context"))
}
#[inline]
pub(crate) fn mcxt_create_default(parent: Option<&HostMemCtx>) -> Result<*mut HostMemCtx, SiftError> {
    Ok(crate::table::f2::pg::alloc_context(parent.map_or(ptr::null_mut(), HostMemCtx::as_ptr).cast(), true)?.cast())
}
#[inline]
pub(crate) fn mcxt_reset(cx: Option<&HostMemCtx>) -> Result<(), SiftError> {
    unsafe { host_mcxt_reset(cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr)) }
}
#[inline]
pub unsafe fn mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    unsafe { host_mcxt_delete(cx) }
}
#[inline]
pub(crate) unsafe fn mcxt_reg_cb(
    cx: &HostMemCtx,
    func: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_host_mcxt_register_cb(cx.as_ptr(), func, arg)) }
}
pub(crate) fn box_in_mcxt<T>(cx: Option<&HostMemCtx>, val: T) -> Result<*mut T, SiftError> {
    let cx_ptr = cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
    // SAFETY: `cx_ptr` is null (current context) or a valid Postgres `HostMemCtx`.
    unsafe { crate::pg::mcxt::pg_own_box(cx_ptr, val).map(|(p, _)| p) }
}
#[inline]
pub fn emit_pg_msg(elevel: i64, msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    let m = std::ffi::CString::new(msg).unwrap_or_default();
    let d = detail.and_then(|s| std::ffi::CString::new(s).ok());
    let h = hint.and_then(|s| std::ffi::CString::new(s).ok());
    let dp = d.as_ref().map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut());
    let hp = h.as_ref().map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut());
    let _ = crate::table::f2::pg::report_message(m.as_ptr().cast_mut(), dp.cast(), hp.cast(), elevel as i32)?;
    Ok(())
}
/* ---- Verified raw offset accessors for C-ABI F1 structs ---- */
pub(crate) use sift_pg_table::types::rd_at;
#[inline]
pub unsafe fn ptr_at(base: *const u8, off: usize) -> *mut c_void {
    unsafe { base.byte_add(off).cast::<core::ffi::c_void>().cast_mut() }
}
pub mod rel_off {
    pub use sift_pg_table::types::CXT;
    pub use sift_pg_table::types::RELID;
    pub use sift_pg_table::types::RELNUMBER;
    pub const INITIALIZED: usize = 16;
    pub const INVALID: usize = 17;
    pub const DIR: usize = 24;
    pub const NWBUF: usize = 32;
    pub const WBUF: usize = 40;
    pub const WBUF_VER: usize = 48;
    pub use sift_pg_table::types::TOMB;
    const AFTER_TOMB: usize = TOMB + size_of::<crate::tomb::abi::CSiftTombLog>();
    pub const TGT_GEN: usize = AFTER_TOMB + 16;
    pub const TGT_BLK: usize = AFTER_TOMB + 24;
    pub const TGT_ROOM: usize = AFTER_TOMB + 32;
    pub const LAYOUT: usize = AFTER_TOMB + 40;
    pub const FRESH: usize = AFTER_TOMB + 56;
    pub const DEFRAG_TOMBS: usize = AFTER_TOMB + 64;
    pub const DEFRAG_SCANS: usize = AFTER_TOMB + 72;
    pub const DEFRAG_FREE: usize = AFTER_TOMB + 80;
    pub const DEFRAG_AT: usize = AFTER_TOMB + 88;
    pub const DEFRAG_VBLOCK: usize = AFTER_TOMB + 96;
    pub const SETTLE_HORIZON: usize = AFTER_TOMB + 104;
    pub use sift_pg_table::types::OPTS;
    const _: () = assert!(OPTS == AFTER_TOMB + 112);
}
pub mod dir_off {
    pub const META: usize = 0;
    pub const META_NDOCS: usize = 32;
    pub use sift_pg_table::types::META_NEXT_VB;
    pub const META_HIGH_WATER: usize = 52;
    pub const META_READS: usize = 624;
    pub use sift_pg_table::types::NSEGS;
    pub use sift_pg_table::types::VERSION;
    pub const SEGS: usize = 736;
}
pub mod scan_off {
    #[inline]
    pub fn slot_tid() -> usize {
        super::pg_off(6)
    }
    #[inline]
    pub fn slot_tail() -> usize {
        super::pg_off(8)
    }
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftColVisibility {
    pub sb: unsafe extern "C" fn(*mut c_void, u32, *mut u64),
    pub page: unsafe extern "C" fn(*mut c_void, u32, *mut u64) -> c_int,
    pub rows: *const c_void,
    pub arg: *mut c_void,
    pub stream: *const c_void,
}
