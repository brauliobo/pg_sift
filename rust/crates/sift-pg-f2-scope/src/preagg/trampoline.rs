//! Generic zero-`Drop` `SIFT_HOST_TRY` trampoline helper (`try_thunk`).
//!
//! Calls a `Copy` closure (which by Rust's type system cannot capture any `Drop`
//! local) inside C's `sift_host_try_thunk`, catching any PG `elog(ERROR)`
//! `siglongjmp` cleanly into `SiftErrBuf` without unwinding across Rust frames.

use crate::f2::preagg::derived_host_plan::shims::sift_bsort_put_raw;
use crate::f2::preagg::derived_plan_api::sched_exec::sift_bsort_next_raw;
use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};

use core::mem::MaybeUninit;
use sift_pg_core::sys::runtime::spool::sift_spool_write;
pub use sift_pg_f2_storage::host::{host_try_unit, try_thunk};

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
            let mut tmp = MaybeUninit::<crate::preagg::derived::abi::SiftDerivedRecord>::zeroed()
                .assume_init();
            super::derived_ledger_api::sift_derived_get(arg.cast(), idx, &mut tmp);
            core::ptr::copy_nonoverlapping(
                (&raw const tmp).cast::<u8>(),
                out,
                core::mem::size_of::<crate::preagg::derived::abi::SiftDerivedRecord>(),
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
            let mut raw = core::ptr::null();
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
                core::mem::size_of::<crate::preagg::derived::abi::SiftDerivedRecord>(),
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
