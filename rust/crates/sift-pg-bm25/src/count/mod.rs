#[cfg(feature = "host-pg")]
pub(crate) mod grouped;
#[cfg(feature = "host-pg")]
pub(crate) mod pages;
use crate::host::pg_mcxt_reset;
use crate::seg_abi::CItemPointerData;
use core::ffi::c_void;
use core::ptr;
#[cfg(feature = "host-pg")]
pub(crate) use grouped::count_grouped;
#[cfg(feature = "host-pg")]
pub(crate) use pages::{count_ranges, pages_from};
use sift_host::SiftError;
pub(super) type VerifyFn = Option<
    unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut sift_abi::handles::Varlena) -> bool,
>;
pub(crate) unsafe fn in_scratch(
    tmpcx: Option<&sift_abi::HostMemCtx>,
    run: impl FnOnce() -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let cx = crate::host::context_ptr(tmpcx);
        let old = crate::dispatch::switch_context(cx.as_ref());
        let result = run();
        drop(old);
        pg_mcxt_reset(cx.as_ref());
        result
    }
}
pub(crate) unsafe fn verify_candidate(
    verify: VerifyFn,
    arg: *mut c_void,
    tid: &mut CItemPointerData,
    needs_doc: bool,
    on_doc: impl FnOnce(*mut sift_abi::handles::Varlena) -> bool,
) -> Result<bool, SiftError> {
    let Some(verify) = verify else { return Ok(false) };
    let mut doc = ptr::null_mut();
    let ok = unsafe { crate::dispatch::host_try(|| verify(arg, tid, needs_doc, &mut doc)) }?;
    Ok(ok && (!needs_doc || on_doc(doc)))
}
