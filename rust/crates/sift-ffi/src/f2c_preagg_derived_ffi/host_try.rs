//! Generic zero-`Drop` `SIFT_HOST_TRY` trampoline helper (`host_try`).
//!
//! Calls a `Copy` closure (which by Rust's type system cannot capture any `Drop`
//! local) inside C's `sift_host_try_thunk`, catching any PG `elog(ERROR)`
//! `siglongjmp` cleanly into `SiftErrBuf` without unwinding across Rust frames.

#[inline]
unsafe fn sift_bsort_next_raw(bs: *mut c_void, data: *mut *const u8, len: *mut u32) -> bool {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_next_raw(bs.cast(), data, len) }
}
#[inline]
unsafe fn sift_bsort_put_raw(bs: *mut c_void, key: u64, data: *const c_void, len: u32) {
    unsafe { crate::r3_apc_ffi::bsort_cursor::sift_bsort_put_raw(bs.cast(), key, data, len) }
}
use core::ffi::c_void;
use core::mem::MaybeUninit;

use sift_abi::{SiftErrBuf, SiftStatus};

unsafe extern "C" {
    fn sift_host_try_thunk(
        thunk: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Runs `f` inside `SIFT_HOST_TRY`, returning `Ok(val)` or `Err(status)` with
/// `err` populated on a PG error.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `f` must not panic.
#[inline]
pub(crate) unsafe fn host_try<T: Copy, F: FnOnce() -> T + Copy>(
    err: *mut SiftErrBuf,
    f: F,
) -> Result<T, SiftStatus> {
    struct State<T, F> {
        f: F,
        out: MaybeUninit<T>,
    }
    unsafe extern "C" fn trampoline<T: Copy, F: FnOnce() -> T + Copy>(raw: *mut c_void) {
        // SAFETY: `raw` points to stack-pinned `State<T, F>`; `F: Copy` guarantees zero `Drop` locals.
        unsafe {
            let st = &mut *raw.cast::<State<T, F>>();
            let func = st.f;
            st.out.write(func());
        }
    }
    let mut st = State {
        f,
        out: MaybeUninit::<T>::uninit(),
    };
    // SAFETY: `trampoline` runs inside C `SIFT_HOST_TRY` and writes `st.out` iff returning `Ok`.
    let status = unsafe { sift_host_try_thunk(trampoline::<T, F>, (&raw mut st).cast(), err) };
    if status == SiftStatus::Ok {
        // SAFETY: `trampoline` initialized `st.out`.
        Ok(unsafe { st.out.assume_init() })
    } else {
        Err(status)
    }
}

/// Runs a `Copy` closure returning `()` inside `SIFT_HOST_TRY`, returning `SiftStatus`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `f` must not panic.
#[inline]
pub(crate) unsafe fn host_try_unit<F: FnOnce() + Copy>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    // SAFETY: delegates to `host_try`.
    match unsafe { host_try(err, f) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

use crate::core_runtime::spool_ffi::sift_spool_write;

/// `SIFT_HOST_TRY`-wrapped `sift_derived_get` callback (`sift_derived_rec_get_try`).
pub(crate) unsafe extern "C" fn sift_derived_rec_get_try(
    arg: *mut c_void,
    idx: core::ffi::c_int,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            let mut tmp =
                MaybeUninit::<super::derived_abi::SiftDerivedRecord>::zeroed().assume_init();
            super::derived_ledger_api::sift_derived_get(arg.cast(), idx, &mut tmp);
            core::ptr::copy_nonoverlapping(
                (&raw const tmp).cast::<u8>(),
                out,
                core::mem::size_of::<super::derived_abi::SiftDerivedRecord>(),
            );
        })
    }
}

/// `SIFT_HOST_TRY`-wrapped `sift_bsort_next_raw` callback (`sift_derived_bsort_next_try`).
pub(crate) unsafe extern "C" fn sift_derived_bsort_next_try(
    arg: *mut c_void,
    out: *mut u8,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *found = false;
        host_try_unit(err, || {
            let mut raw: *const u8 = core::ptr::null();
            let mut len = 0u32;
            if sift_bsort_next_raw(arg, &mut raw, &mut len) {
                core::ptr::copy_nonoverlapping(raw, out, len as usize);
                *found = true;
            }
        })
    }
}

/// `SIFT_HOST_TRY`-wrapped spool write callback (`sift_host_derived_dir_spool_put_try`).
pub(crate) unsafe extern "C" fn sift_host_derived_dir_spool_put_try(
    arg: *mut c_void,
    raw: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            sift_spool_write(
                arg,
                raw.cast(),
                core::mem::size_of::<super::derived_abi::SiftDerivedRecord>(),
            );
        })
    }
}

/// `SIFT_HOST_TRY`-wrapped bsort put callback (`sift_host_derived_retire_put_try`).
pub(crate) unsafe extern "C" fn sift_host_derived_retire_put_try(
    arg: *mut c_void,
    key: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            sift_bsort_put_raw(arg, key, data.cast(), len);
        })
    }
}
