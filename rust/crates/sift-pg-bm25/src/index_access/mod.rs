pub mod am;
pub mod build;
pub(crate) mod byte_sort;
pub(crate) mod custom_scan;
pub(crate) mod doc;
pub(crate) mod document;
pub(crate) mod facets;
pub(crate) mod fallback;
pub(crate) mod funcs;
pub mod host;
pub(crate) mod index_support;
pub(crate) mod key_values;
pub(crate) mod keyed_scan;
pub(crate) mod parallel_build;
pub(crate) mod requests;
pub use crate::index_access::host::system as host_a;
pub(crate) mod ranges_exec;
pub(crate) mod row_texts;
pub(crate) mod safe_requests;
pub(crate) mod scan_exec;
pub(crate) mod scan_init;
pub(crate) mod scan_recheck;
pub(crate) mod shared_build;
pub(crate) mod sorted_docs;
pub(crate) mod sqlstate;
pub(crate) mod stored;
#[cfg(feature = "testing")]
pub(crate) mod test_gate;
pub mod ts;
pub(crate) mod unique;
pub(crate) mod visible_rows;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
#[inline]
pub(crate) fn pg_call<T>(rel: Option<&HostRel>, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    unsafe {
        sift_pg_base::pg::entry::run(rel.map_or(core::ptr::null_mut(), HostRel::as_ptr), || f().map_err(Into::into))
    }
}
#[inline]
pub(crate) fn guarded_call<T, F: FnMut() -> T>(f: F) -> Result<T, SiftError> {
    unsafe { crate::dispatch::host_try(f) }
}
#[inline]
pub(crate) fn pack_tid(blk: u32, off: u16) -> u64 {
    (u64::from(blk) << 16) | u64::from(off)
}
#[inline]
pub(crate) fn unpack_tid(key: u64) -> (u32, u16) {
    ((key >> 16) as u32, (key & 0xFFFF) as u16)
}
#[inline]
pub(crate) fn block_sb(blk: u32) -> u32 {
    blk >> sift_bm25::SIFT_SB_SHIFT
}
#[inline]
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    if crate::c::sift_host_interrupt_pending() {
        unsafe { sift_pg_base::host_result!(crate::index_access::host::system::bm25a_check_interrupts_try()) }?;
    }
    Ok(())
}
pub(crate) use crate::host::check_stack_err as check_stack_depth;
pub(crate) fn create_sub_mcxt(name: &'static core::ffi::CStr, tracked: bool) -> Result<*mut HostMemCtx, SiftError> {
    let parent = unsafe { sift_pg_base::pg::context(crate::index_access::host::system::bm25a_mcxt_current()) };
    create_child_mcxt(parent, name, tracked)
}
fn create_child_mcxt(
    parent: &HostMemCtx,
    name: &'static core::ffi::CStr,
    tracked: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe { host_a::bm25a_mcxt_create_try(parent, name, tracked) }
}
pub(crate) fn child_context<'p>(
    parent: McxtRef<'p>,
    name: &'static core::ffi::CStr,
) -> Result<PgMemCtx<'p>, SiftError> {
    new_context(parent, name, true)
}
/// `tracked` is for contexts that hold much; the others have small blocks.
fn new_context<'p>(
    parent: McxtRef<'p>,
    name: &'static core::ffi::CStr,
    tracked: bool,
) -> Result<PgMemCtx<'p>, SiftError> {
    // SAFETY: `parent` is valid for `'p`, and the new context belongs to this owner.
    unsafe {
        let cx = create_child_mcxt(sift_pg_base::pg::context(parent.as_ptr()), name, tracked)?;
        PgMemCtx::from_owned(cx)
    }
    .ok_or_else(|| SiftError::invariant("no memory context"))
}
/// Runs `body` with the memory context that is current.
pub(crate) fn with_current<T>(body: impl FnOnce(McxtRef<'_>) -> T) -> T {
    // SAFETY: the context that is current stays alive until the caller of this function returns.
    body(unsafe { McxtRef::from_raw(core::ptr::null_mut()) })
}
/// Runs `body` in a new memory context, which is deleted after it.
pub(crate) fn in_context<T>(
    name: &'static core::ffi::CStr,
    tracked: bool,
    body: impl FnOnce(McxtRef<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    with_current(|parent| {
        let cx = new_context(parent, name, tracked)?;
        cx.mcxt().switch(|| body(cx.mcxt()))
    })
}
pub(crate) fn with_errctx<T>(relid: u32, f: impl FnOnce() -> T) -> T {
    let mut ctx = core::mem::MaybeUninit::<sift_pg_base::abi::engine::CErrCtx>::uninit();
    unsafe { crate::bm25::sift_errctx_push(ctx.as_mut_ptr(), relid) };
    let res = f();
    unsafe { crate::bm25::sift_errctx_pop(ctx.as_mut_ptr()) };
    res
}
#[inline]
pub(crate) fn status_from_err(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> sift_abi::SiftStatus {
    unsafe { crate::guard::run_ffi(err, f) }
}
