use core::ffi::c_int;
use sift_host::SiftError;
use sift_shm::ring_test::{RING_SITES_MAX, RingSiteTracker, ring_walk_params_valid, ring_walk_verify};
use std::sync::Mutex;
static RING_TRACKER: Mutex<RingSiteTracker> = Mutex::new(RingSiteTracker::new());
pub fn sift_rs_ring_test_note(site: &str, at: u32) -> Result<(), SiftError> {
    let mut guard = RING_TRACKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .note(site, at)
        .map_err(|_| SiftError::invariant(format!("more rings than the {RING_SITES_MAX} of core/ring_test.c")))
}
pub fn sift_rs_ring_test_clear() {
    let mut guard = RING_TRACKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clear();
}
pub fn sift_rs_ring_test_count() -> c_int {
    let guard = RING_TRACKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.len() as i32
}
pub fn sift_rs_ring_test_get(idx: usize) -> Option<(String, u64, u64)> {
    let guard = RING_TRACKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ent = guard.get(idx)?;
    Some((ent.site.clone(), ent.takes, ent.wraps))
}
pub fn sift_rs_ring_test_walk(slots: u32, steps: u32) -> Result<bool, SiftError> {
    if !ring_walk_params_valid(slots, steps) {
        return Err(SiftError::invalid(
            "sift._test_ring_walk: slots must be a power of two and steps at most 10000000".to_owned(),
        ));
    }
    let mut guard = RING_TRACKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    ring_walk_verify(slots, steps, &mut guard)
        .map_err(|_| SiftError::invariant(format!("more rings than the {RING_SITES_MAX} of core/ring_test.c")))
}
