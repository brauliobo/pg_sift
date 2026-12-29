use sift_pg_base::zero::FromZeros;
pub(crate) mod am;
pub(crate) mod build;
pub(crate) mod custom_scan;
pub(crate) mod doc;
pub(crate) mod facet;
pub(crate) mod facet_access;
pub(crate) mod facet_exec;
pub(crate) mod facet_f2;
pub(crate) mod facet_reduce;
pub(crate) mod fallback;
pub(crate) mod funcs;
pub mod host;
pub(crate) mod index_support;
pub(crate) mod keyed_scan;
pub(crate) mod parallel_build;
pub(crate) mod requests;
pub use crate::index_access::host::system as host_a;
pub(crate) mod ranges_exec;
pub(crate) mod scan_exec;
pub(crate) mod scan_init;
pub(crate) mod scan_recheck;
pub mod ts;
pub(crate) mod unique;
use crate::guard::call_host;
use crate::pg::externs::sift_pg_raise_status;
use crate::pg::frame::{sift_ffi_frame_pop, sift_ffi_frame_push};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[inline]
pub(crate) fn pg_call<T>(rel: *mut HostRel, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    unsafe {
        let mut frame = [0usize; 4];
        let mut eb = SiftErrBuf::default();
        let mut out: Option<T> = None;
        let fp = frame.as_mut_ptr().cast();
        sift_ffi_frame_push(fp, rel);
        let st = crate::guard::run_ffi(&mut eb, || {
            out = Some(f()?);
            Ok(())
        });
        sift_ffi_frame_pop(fp);
        if st != SiftStatus::Ok {
            drop(out);
            sift_pg_raise_status(fp.cast(), st, &eb);
        }
        match out {
            Some(v) => v,
            None => sift_pg_raise_status(fp.cast(), SiftStatus::ErrInvariant, &eb),
        }
    }
}
#[inline]
pub(crate) fn guarded_call<T, F: FnMut() -> T>(f: F) -> Result<T, SiftError> {
    let mut out: Option<T> = None;
    call_host(|eb| {
        let (st, val) = unsafe { crate::dispatch::host_try_val(eb, f) };
        out = val;
        st
    })?;
    out.ok_or_else(|| SiftError::invariant("guarded_call completed without output"))
}
#[inline]
pub(crate) unsafe fn guarded_status(err: *mut SiftErrBuf, f: impl FnMut()) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || guarded_call(f)) }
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
pub(crate) fn zeroed_analyzer_cfg() -> crate::SiftAnalyzerConfig {
    FromZeros::new_zeroed()
}
#[inline]
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    if unsafe { crate::c::sift_host_interrupt_pending() } {
        unsafe {
            sift_pg_base::host_result!(
                crate::index_access::host::system::bm25a_check_interrupts_try()
            )
        }?;
    }
    Ok(())
}
#[inline]
pub(crate) fn check_stack_depth() -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(crate::index_access::host::system::bm25a_check_stack_try())
    }
}
pub(crate) fn create_sub_mcxt(
    name: &core::ffi::CStr,
    tracked: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    let parent = unsafe { crate::index_access::host::system::bm25a_mcxt_current() };
    create_child_mcxt(parent, name, tracked)
}
fn create_child_mcxt(
    parent: *mut HostMemCtx,
    name: &core::ffi::CStr,
    tracked: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| unsafe {
        crate::index_access::host::system::bm25a_mcxt_create_try(
            parent,
            name.as_ptr(),
            tracked,
            output,
            eb,
        )
    })
}
#[inline]
pub(crate) fn with_mcxt<T>(
    cx: *mut HostMemCtx,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let old = unsafe { crate::index_access::host::system::bm25a_mcxt_switch(cx) };
    let res = f();
    unsafe { crate::index_access::host::system::bm25a_mcxt_switch(old) };
    res
}
pub(crate) fn with_errctx<T>(
    relid: u32,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut ctx = core::mem::MaybeUninit::<sift_pg_base::abi::engine::CErrCtx>::uninit();
    unsafe { crate::bm25::sift_errctx_push(ctx.as_mut_ptr(), relid) };
    let res = f();
    unsafe { crate::bm25::sift_errctx_pop(ctx.as_mut_ptr()) };
    res
}
pub(crate) unsafe fn register_box_drop<T>(
    mcxt: *mut HostMemCtx,
    val: Box<T>,
) -> Result<*mut T, SiftError> {
    unsafe {
        unsafe extern "C" fn drop_boxed<T>(p: *mut c_void) {
            if !p.is_null() {
                drop(unsafe { Box::from_raw(p.cast::<T>()) });
            }
        }
        let raw = Box::into_raw(val);
        let mut slot = core::ptr::null_mut();
        let res = sift_pg_base::host_result!(crate::index_access::host::system::bm25a_rs_own_try(
            mcxt,
            raw.cast(),
            drop_boxed::<T>,
            &mut slot
        ));
        if let Err(e) = res {
            drop(Box::from_raw(raw));
            return Err(e);
        }
        Ok(raw)
    }
}
pub(crate) fn pg_ereport(
    code: c_int,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftError {
    let m = std::ffi::CString::new(msg).unwrap_or_else(|_| c"sift error".to_owned());
    let d = detail.and_then(|s| std::ffi::CString::new(s).ok());
    let h = hint.and_then(|s| std::ffi::CString::new(s).ok());
    let dp: *const c_char = d.as_ref().map_or(core::ptr::null(), |s| s.as_ptr());
    let hp: *const c_char = h.as_ref().map_or(core::ptr::null(), |s| s.as_ptr());
    match unsafe {
        sift_pg_base::host_result!(crate::index_access::host::system::bm25a_ereport_try(
            code,
            m.as_ptr(),
            dp,
            hp
        ))
    } {
        Err(e) => e,
        Ok(()) => SiftError::invariant(msg.to_owned()),
    }
}
#[inline]
pub(crate) fn status_from_err(
    err: *mut SiftErrBuf,
    f: impl FnOnce() -> Result<(), SiftError>,
) -> sift_abi::SiftStatus {
    unsafe { crate::guard::run_ffi(err, f) }
}
