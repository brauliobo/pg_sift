pub(crate) use crate::pg::externs::MemoryContextMemAllocated;
pub use crate::pg::mcxt::host_mcxt_delete as mcxt_delete;
pub(crate) use crate::store::abi::sift_dir_version;
use core::ffi::CStr;
use core::mem::ManuallyDrop;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::PgMemCtx;
pub(crate) use sift_pg_table::types::sift_host_mcxt_register_cb;
#[inline]
pub(crate) fn isolation_is_serializable() -> bool {
    (unsafe { sift_pg_sys::pg::XactIsoLevel }) == 3
}
#[inline]
pub fn isolation_uses_xact_snapshot() -> bool {
    (unsafe { sift_pg_sys::pg::XactIsoLevel }) >= 2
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
/// A child context that goes with its parent. Its owner only resets it: the parent deletes its children before it drops
/// the state that holds them, so the owner must not delete it a second time.
pub(crate) type ChildCtx<'p> = ManuallyDrop<PgMemCtx<'p>>;

pub(crate) fn child_ctx(cx: Option<PgMemCtx<'_>>) -> Result<ChildCtx<'_>, SiftError> {
    cx.map(ManuallyDrop::new).ok_or_else(|| SiftError::invariant("no memory context"))
}
pub(crate) fn box_in_mcxt<T>(cx: &HostMemCtx, val: T) -> Result<&mut T, SiftError> {
    unsafe {
        // SAFETY: this context owns the registered box until reset.
        let (p, _) = crate::pg::mcxt::pg_own_box(cx.as_ptr(), val)?;
        p.as_mut().ok_or_else(|| SiftError::invariant("missing context allocation"))
    }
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
