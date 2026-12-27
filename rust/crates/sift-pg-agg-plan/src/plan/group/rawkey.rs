//! Thin C-ABI FFI bridge for `src/agg/ht/rawkey.h`, backed by `#![forbid(unsafe_code)]`
//! `sift_plan_ir::rawkey::RawKeysCore` and `sift_ht::hash::hash_bytes`.

use core::ffi::c_void;
pub use sift_pg_agg_exec::shared::plan::group_rawkey::SiftRsRawKeys;

use crate::plan::common::c_slice;
use crate::plan::common::req_mut;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::hash::hash_bytes;
use sift_plan_ir::rawkey::RawKeysCore;

/// Creates a new `SiftRsRawKeys` handle.
pub extern "C" fn sift_rs_rawkeys_new() -> *mut SiftRsRawKeys {
    Box::into_raw(Box::new(SiftRsRawKeys(RawKeysCore::new())))
}

/// Drops a `SiftRsRawKeys` handle.
///
/// # Safety
/// `m` must be null or a pointer returned by `sift_rs_rawkeys_new` and not yet dropped.
pub unsafe extern "C" fn sift_rs_rawkeys_drop(m: *mut c_void) {
    if !m.is_null() {
        // SAFETY: `m` was allocated by `Box::into_raw` in `sift_rs_rawkeys_new`.
        unsafe { drop(Box::from_raw(m.cast::<SiftRsRawKeys>())) };
    }
}

/// Pre-sizes an empty `SiftRsRawKeys` table (`sift_rawkeys_presize`).
///
/// # Safety
/// `m` must be a valid mutable `SiftRsRawKeys` pointer.
pub unsafe extern "C" fn sift_rs_rawkeys_presize(m: *mut SiftRsRawKeys, n: u32) {
    // SAFETY: caller passes a valid mutable handle.
    if let Some(rk) = unsafe { m.as_mut() } {
        rk.0.presize(n);
    }
}

/// Looks up or inserts `p[..len]` and writes its `*mut u32` code pointer to `out`.
///
/// # Safety
/// `m` must be a valid mutable `SiftRsRawKeys`; `p` valid for `len` bytes when
/// `len > 0`; `out` writable; `err` null or valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_rawkeys_code(
    m: *mut SiftRsRawKeys,
    p: *const c_void,
    len: u32,
    out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let (rk, out_slot, key) = (
                    req_mut(m, "sift_rs_rawkeys_code")?,
                    req_mut(out, "sift_rs_rawkeys_code: out")?,
                    c_slice(p.cast::<u8>(), len as usize),
                );
                let slot = rk.0.code_mut(key, hash_bytes).map_err(|_| {
                    SiftError::limit(
                        "an aggregate key column has more distinct values than one interner holds",
                        "Group by fewer keys, or run the statement with sift.enable_agg = off.",
                    )
                })?;
                *out_slot = core::ptr::from_mut(slot);
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// Returns resident bytes tracked by `SiftRsRawKeys` (`sift_rawkeys_bytes`).
///
/// # Safety
/// `m` must be a valid readable `SiftRsRawKeys` pointer.
pub unsafe extern "C" fn sift_rs_rawkeys_bytes(m: *const SiftRsRawKeys) -> u64 {
    // SAFETY: caller passes a valid readable handle.
    unsafe { m.as_ref() }.map_or(0, |rk| rk.0.memory_bytes())
}

/// Clears all entries and resets hash table (`sift_rawkeys_reset`).
///
/// # Safety
/// `m` must be a valid mutable `SiftRsRawKeys` pointer.
pub unsafe extern "C" fn sift_rs_rawkeys_reset(m: *mut SiftRsRawKeys) {
    // SAFETY: caller passes a valid mutable handle.
    if let Some(rk) = unsafe { m.as_mut() } {
        rk.0.reset();
    }
}
