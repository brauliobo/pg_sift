use core::ffi::c_void;
use sift_bm25::estimate_cache::{EstimateCache, EstimateVal};
use sift_bm25::wbuf_codec::wbuf_bloom_has;
use std::sync::{LazyLock, Mutex};
/// C-ABI mirror of `SiftEstimate` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEstimateC {
    pub docs: f64,
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
    pub ndocs: f64,
}
impl From<SiftEstimateC> for EstimateVal {
    fn from(e: SiftEstimateC) -> Self {
        Self {
            docs: e.docs,
            postings: e.postings,
            terms: e.terms,
            range_terms: e.range_terms,
            ndocs: e.ndocs,
        }
    }
}
impl From<EstimateVal> for SiftEstimateC {
    fn from(e: EstimateVal) -> Self {
        Self {
            docs: e.docs,
            postings: e.postings,
            terms: e.terms,
            range_terms: e.range_terms,
            ndocs: e.ndocs,
        }
    }
}
static EST_CACHE: LazyLock<Mutex<EstimateCache>> =
    LazyLock::new(|| Mutex::new(EstimateCache::new()));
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
pub unsafe fn sift_rs_est_cache_find(key: &[u8], tick: u64, est_out: *mut SiftEstimateC) -> bool {
    unsafe {
        if est_out.is_null() {
            return false;
        }
        let k = key;
        let Some(found) = with_est_cache(|c| c.find(k, tick)) else {
            return false;
        };
        *est_out = SiftEstimateC::from(found);
        true
    }
}
pub unsafe fn sift_rs_est_cache_store(
    key: &[u8],

    est: *const SiftEstimateC,
    limit_bytes: usize,
    tick: u64,
    stress: bool,
) -> bool {
    if est.is_null() {
        return false;
    }
    let (k, ev) = unsafe { (key, EstimateVal::from(*est)) };
    with_est_cache(|c| c.store(k, ev, limit_bytes, tick, stress))
}
pub fn sift_rs_est_cache_drop_prefix(prefix: &[u8]) {
    let p = prefix;
    let _ = with_est_cache(|c| c.drop_prefix(p));
}
/* ---- BM25 wbuf.c helpers ---- */
pub(crate) fn wbuf_bloom_has_rs(bloom: &[u64], h: u32) -> bool {
    let words = bloom;
    wbuf_bloom_has(words, h)
}
