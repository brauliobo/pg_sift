use super::cstr_or_empty;
use crate::guard::opt_slice_mut;
use core::ffi::{c_char, c_int};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::ring_test::{
    RING_SITES_MAX, RingSiteTracker, ring_walk_params_valid, ring_walk_verify,
};
use std::sync::Mutex;
static RING_TRACKER: Mutex<RingSiteTracker> = Mutex::new(RingSiteTracker::new());
pub unsafe fn sift_rs_ring_test_note(site: *const c_char, at: u32) -> Result<(), SiftError> {
    let name = unsafe { cstr_or_empty(site) };
    let mut guard = RING_TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.note(name, at).map_err(|_| SiftError::Invariant {
        msg: format!("more rings than the {RING_SITES_MAX} of core/ring_test.c"),
    })
}
pub extern "C" fn sift_rs_ring_test_clear() {
    let mut guard = RING_TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clear();
}
pub extern "C" fn sift_rs_ring_test_count() -> c_int {
    let guard = RING_TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.len() as c_int
}
pub unsafe extern "C" fn sift_rs_ring_test_get(
    idx: c_int,
    site_buf: *mut c_char,
    cap: usize,
    takes_out: *mut u64,
    wraps_out: *mut u64,
) -> bool {
    unsafe {
        let guard = RING_TRACKER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(ent) = guard.get(idx.max(0) as usize) else {
            return false;
        };
        if !site_buf.is_null() && cap > 0 {
            let dst = opt_slice_mut(site_buf.cast::<u8>(), cap);
            let bytes = ent.site.as_bytes();
            let n = bytes.len().min(cap - 1);
            dst[..n].copy_from_slice(&bytes[..n]);
            dst[n] = 0;
        }
        {
            if let Some(p) = takes_out.as_mut() {
                *p = ent.takes;
            }
            if let Some(p) = wraps_out.as_mut() {
                *p = ent.wraps;
            }
        }
        true
    }
}
pub unsafe extern "C" fn sift_rs_ring_test_walk(
    slots: u32,
    steps: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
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
            let ok =
                ring_walk_verify(slots, steps, &mut guard).map_err(|_| SiftError::Invariant {
                    msg: format!("more rings than the {RING_SITES_MAX} of core/ring_test.c"),
                })?;
            {
                if let Some(p) = ok_out.as_mut() {
                    *p = ok;
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
