//! PostgreSQL index builds, scans, facets and document access.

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
pub use crate::index_access::host::system as host_a;
pub(crate) mod ranges_exec;
pub(crate) mod scan_exec;
pub(crate) mod scan_init;
pub(crate) mod scan_recheck;
pub mod ts;
pub(crate) mod unique;

use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::call_host;
use crate::pg::externs::sift_pg_raise_status;
use crate::pg::frame::{sift_ffi_frame_pop, sift_ffi_frame_push};

/// Executes a fallible Rust closure behind a PostgreSQL `SiftFfiFrame` and raises any error
/// into PostgreSQL via `sift_pg_raise_status` with zero live `Drop` locals on the Rust stack.
#[inline]
pub(crate) fn pg_call<T>(rel: *mut HostRel, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut frame = [0usize; 4];
    let mut eb = SiftErrBuf::zeroed();
    let mut out: Option<T> = None;
    let fp = frame.as_mut_ptr().cast();
    // SAFETY: `frame` has exact `sizeof(SiftFfiFrame)` (4 pointers) and alignment.
    unsafe { sift_ffi_frame_push(fp, rel) };
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            out = Some(f()?);
            Ok(())
        })
    };
    unsafe { sift_ffi_frame_pop(fp) };
    if st != SiftStatus::Ok {
        drop(out);
        // SAFETY: `out` is dropped and `f` was consumed inside `run_ffi`; zero live `Drop` locals.
        unsafe { sift_pg_raise_status(fp.cast(), st, &eb) };
    }
    match out {
        Some(v) => v,
        None => unsafe { sift_pg_raise_status(fp.cast(), SiftStatus::ErrInvariant, &eb) },
    }
}

/// Calls a potentially PG-raising Rust/C function inside C's `SIFT_HOST_TRY` (`bm25a_call_try`)
/// so any `siglongjmp` lands in C without unwinding caller Rust frames with live `Drop` locals.
///
/// The closure `f` MUST NOT hold live `Drop` locals while calling a `longjmp`-capable callee.
#[inline]
pub(crate) fn guarded_call<T, F: FnMut() -> T>(f: F) -> Result<T, SiftError> {
    let mut out = core::mem::MaybeUninit::<T>::uninit();
    call_host(|eb| unsafe { crate::dispatch::host_try_out(out.as_mut_ptr(), eb, f) })?;
    // SAFETY: `bm25a_call_try` returned `Ok`, so `host_try_out` initialized `out`.
    Ok(unsafe { out.assume_init() })
}

/// Helper converting `Result<(), SiftError>` into `(SiftStatus, *mut SiftErrBuf)` for host wrappers.
#[inline]
pub(crate) unsafe fn guarded_status(err: *mut SiftErrBuf, f: impl FnMut()) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || guarded_call(f)) }
}

/// Packs a PostgreSQL `(block, offset)` TID into a 64-bit `SiftKey`.
#[inline]
pub(crate) fn pack_tid(blk: u32, off: u16) -> u64 {
    (u64::from(blk) << 16) | u64::from(off)
}

/// Unpacks a 64-bit `SiftKey` into `(block, offset)`.
#[inline]
pub(crate) fn unpack_tid(key: u64) -> (u32, u16) {
    ((key >> 16) as u32, (key & 0xFFFF) as u16)
}

/// Computes `sift_block_sb(blk)` (`blk >> SIFT_SB_SHIFT`).
#[inline]
pub(crate) fn block_sb(blk: u32) -> u32 {
    blk >> sift_bm25::SIFT_SB_SHIFT
}

/// Returns a zero-initialized `SiftAnalyzerConfig`.
#[inline]
pub(crate) fn zeroed_analyzer_cfg() -> crate::SiftAnalyzerConfig {
    // SAFETY: `SiftAnalyzerConfig` is a plain C-ABI struct of integers/bools/arrays.
    unsafe { core::mem::zeroed() }
}

/// Checks for PostgreSQL query interrupts safely via `SIFT_HOST_TRY`.
#[inline]
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    // SAFETY: lock-free volatile read followed by `SIFT_HOST_TRY`-guarded `CHECK_FOR_INTERRUPTS`.
    if unsafe { crate::c::sift_host_interrupt_pending() } {
        unsafe {
            sift_pg_base::host_result!(
                crate::index_access::host::system::bm25a_check_interrupts_try()
            )
        }?;
    }
    Ok(())
}

/// Checks PostgreSQL stack depth safely via `SIFT_HOST_TRY`.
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

/// Runs a fallible closure inside a PG `MemoryContext`, restoring the previous context on both
/// success and error so no error path leaves `CurrentMemoryContext` switched.
#[inline]
pub(crate) fn with_mcxt<T>(
    cx: *mut HostMemCtx,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    // SAFETY: `bm25a_mcxt_switch` is a non-throwing PG pointer swap.
    let old = unsafe { crate::index_access::host::system::bm25a_mcxt_switch(cx) };
    let res = f();
    // SAFETY: restores the saved `MemoryContext` unconditionally.
    unsafe { crate::index_access::host::system::bm25a_mcxt_switch(old) };
    res
}

/// Registers a Rust `Box<T>` for automatic drop when PG `mcxt` resets or is deleted.
///
/// # Safety
/// `mcxt` must be a valid PG `MemoryContext`.
pub(crate) unsafe fn register_box_drop<T>(
    mcxt: *mut HostMemCtx,
    val: Box<T>,
) -> Result<*mut T, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        unsafe extern "C" fn drop_boxed<T>(p: *mut c_void) {
            if !p.is_null() {
                // SAFETY: `p` was created via `Box::into_raw`.
                drop(unsafe { Box::from_raw(p.cast::<T>()) });
            }
        }
        let raw = Box::into_raw(val);
        let mut slot = core::ptr::null_mut();
        let res = sift_pg_base::host_result!(crate::index_access::host::system::bm25a_rs_own_try(
            mcxt,
            raw.cast::<c_void>(),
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

/// Helper to raise a formatted PG error via `SIFT_HOST_TRY` preserving exact PG errcode/detail/hint.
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
        Ok(()) => SiftError::Invariant {
            msg: msg.to_owned(),
        },
    }
}

/// Standard `SiftErrBuf` wrapper helper for C entrypoints.
#[inline]
pub(crate) fn status_from_err(
    err: *mut SiftErrBuf,
    f: impl FnOnce() -> Result<(), SiftError>,
) -> sift_abi::SiftStatus {
    // SAFETY: `err` is valid per FFI entrypoint contract.
    unsafe { crate::guard::run_ffi(err, f) }
}
