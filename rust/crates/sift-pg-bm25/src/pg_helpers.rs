//! Thin PG-only C-ABI shims for stateful BM25 C modules (`src/bm25/estimate.c`,
//! `src/bm25/build/runs.c`, `src/bm25/wbuf.c`, `src/bm25/merge/ranges.c`,
//! `src/bm25/planner/{path,attr}.c`), backed by `#![forbid(unsafe_code)]` `sift-bm25`.

use core::ffi::{c_int, c_void};
use std::sync::{LazyLock, Mutex};

use sift_bm25::estimate_cache::{EstimateCache, EstimateVal};
use sift_bm25::wbuf_codec::wbuf_bloom_has;

/// C-ABI mirror of `SiftEstimate` in `src/bm25/eval/eval.h`.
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

/// # Safety
/// `key[..len]` must be readable and `est_out` must be writable.
pub unsafe extern "C" fn sift_rs_est_cache_find(
    key: *const u8,
    len: usize,
    tick: u64,
    est_out: *mut SiftEstimateC,
) -> bool {
    if est_out.is_null() {
        return false;
    }
    // SAFETY: `key[..len]` is readable when non-null.
    let k = unsafe { crate::guard::opt_slice(key, len) };
    let Some(found) = with_est_cache(|c| c.find(k, tick)) else {
        return false;
    };
    // SAFETY: `est_out` is verified non-null.
    unsafe { *est_out = SiftEstimateC::from(found) };
    true
}

/// # Safety
/// `key[..len]` and `est` must be readable.
pub unsafe extern "C" fn sift_rs_est_cache_store(
    key: *const u8,
    len: usize,
    est: *const SiftEstimateC,
    limit_bytes: usize,
    tick: u64,
    stress: bool,
) -> bool {
    if est.is_null() {
        return false;
    }
    // SAFETY: `key[..len]` and `est` are valid.
    let (k, ev) = unsafe { (crate::guard::opt_slice(key, len), EstimateVal::from(*est)) };
    with_est_cache(|c| c.store(k, ev, limit_bytes, tick, stress))
}

/// # Safety
/// `prefix[..len]` must be readable.
pub unsafe extern "C" fn sift_rs_est_cache_drop_prefix(prefix: *const u8, len: usize) {
    // SAFETY: `prefix[..len]` is readable when non-null.
    let p = unsafe { crate::guard::opt_slice(prefix, len) };
    let _ = with_est_cache(|c| c.drop_prefix(p));
}

/* ---- BM25 wbuf.c helpers ---- */

pub(crate) unsafe fn wbuf_bloom_has_rs(bloom: *const u64, nwords: c_int, h: u32) -> bool {
    // SAFETY: `bloom[..nwords]` is readable when non-null and positive.
    let words = unsafe { crate::guard::opt_slice(bloom, nwords.max(0) as usize) };
    wbuf_bloom_has(words, h)
}
