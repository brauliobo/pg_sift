//! Thin C-ABI FFI shim for `src/core/ring_test.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_shm::ring_test_ops`.

use core::ffi::{c_char, c_int};
use std::sync::Mutex;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::ring_test_ops::{
    RING_SITES_MAX, RingSiteTracker, ring_walk_params_valid, ring_walk_verify,
};

use super::cstr_or_empty;
use crate::ffi_guard;
use crate::guard::opt_slice_mut;

static RING_TRACKER: Mutex<RingSiteTracker> = Mutex::new(RingSiteTracker::new());

/// Records a ring acquisition for `src/core/ring_test.c`.
///
/// # Safety
/// `site` must be a valid NUL-terminated C string; `err` writable.
pub unsafe extern "C" fn sift_rs_ring_test_note(
    site: *const c_char,
    at: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a valid C string.
        let name = unsafe { cstr_or_empty(site) };
        let mut guard = RING_TRACKER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.note(name, at).map_err(|_| SiftError::Invariant {
            msg: format!("more rings than the {RING_SITES_MAX} of core/ring_test.c"),
        })
    })
}

/// Clears tracked ring sites.
pub extern "C" fn sift_rs_ring_test_clear() {
    let mut guard = RING_TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clear();
}

/// Returns number of tracked ring sites.
pub extern "C" fn sift_rs_ring_test_count() -> c_int {
    let guard = RING_TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.len() as c_int
}

/// Reads tracked ring site `idx` into `site_buf`, `takes_out`, `wraps_out`.
///
/// # Safety
/// `site_buf` must be writable for `cap` bytes; out pointers writable when non-null.
pub unsafe extern "C" fn sift_rs_ring_test_get(
    idx: c_int,
    site_buf: *mut c_char,
    cap: usize,
    takes_out: *mut u64,
    wraps_out: *mut u64,
) -> bool {
    let guard = RING_TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(ent) = guard.get(idx.max(0) as usize) else {
        return false;
    };
    if !site_buf.is_null() && cap > 0 {
        // SAFETY: caller guarantees `site_buf` is writable for `cap` bytes.
        let dst = unsafe { opt_slice_mut(site_buf.cast::<u8>(), cap) };
        let bytes = ent.site.as_bytes();
        let n = bytes.len().min(cap - 1);
        dst[..n].copy_from_slice(&bytes[..n]);
        dst[n] = 0;
    }
    // SAFETY: caller provides writable out pointers when non-null.
    unsafe {
        if let Some(p) = takes_out.as_mut() {
            *p = ent.takes;
        }
        if let Some(p) = wraps_out.as_mut() {
            *p = ent.wraps;
        }
    }
    true
}

/// Verifies wraparound ring walk for `src/core/ring_test.c`.
///
/// # Safety
/// `ok_out` and `err` must be writable.
pub unsafe extern "C" fn sift_rs_ring_test_walk(
    slots: u32,
    steps: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !ring_walk_params_valid(slots, steps) {
            return Err(SiftError::InvalidParam {
                msg:
                    "sift._test_ring_walk: slots must be a power of two and steps at most 10000000"
                        .to_owned(),
            });
        }
        let mut guard = RING_TRACKER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ok = ring_walk_verify(slots, steps, &mut guard).map_err(|_| SiftError::Invariant {
            msg: format!("more rings than the {RING_SITES_MAX} of core/ring_test.c"),
        })?;
        // SAFETY: caller provides writable `ok_out`.
        unsafe {
            if let Some(p) = ok_out.as_mut() {
                *p = ok;
            }
        }
        Ok(())
    })
}
