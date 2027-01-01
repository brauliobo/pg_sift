use core::ffi::c_void;
use sift_bm25::estimate_cache::{EstimateCache, EstimateVal};
use std::sync::{LazyLock, Mutex};
static EST_CACHE: LazyLock<Mutex<EstimateCache>> = LazyLock::new(|| Mutex::new(EstimateCache::new()));
fn with_est_cache<R>(f: impl FnOnce(&mut EstimateCache) -> R) -> R {
    let mut g = EST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}
pub extern "C" fn sift_rs_est_cache_oldest(_ctx: *mut c_void) -> u64 {
    with_est_cache(|c| c.oldest_tick())
}
pub extern "C" fn sift_rs_est_cache_evict_one(_ctx: *mut c_void) -> bool {
    with_est_cache(|c| c.evict_one())
}
pub extern "C" fn sift_rs_est_cache_evict_all(_ctx: *mut c_void) {
    with_est_cache(|c| c.evict_all());
}
pub extern "C" fn sift_rs_est_cache_bytes(_ctx: *mut c_void) -> usize {
    with_est_cache(|c| c.total_bytes())
}
pub fn sift_rs_est_cache_find(key: &[u8], tick: u64) -> Option<EstimateVal> {
    with_est_cache(|c| c.find(key, tick))
}
pub fn sift_rs_est_cache_store(key: &[u8], est: EstimateVal, limit_bytes: usize, tick: u64, stress: bool) -> bool {
    with_est_cache(|c| c.store(key, est, limit_bytes, tick, stress))
}
pub fn sift_rs_est_cache_drop_prefix(prefix: &[u8]) {
    with_est_cache(|c| c.drop_prefix(prefix));
}
