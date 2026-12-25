//! Backend-local dimension cache registry (`sift_agg_vexpr::dim_cache_ops`)
//! used directly by `r3_apv_ffi::core_a::{dim_cache, dim_plan, dim_keyed}`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::dim_cache_ops::{DimCacheEntry, DimCacheRegistry};

thread_local! {
    static DIM_CACHE: RefCell<DimCacheRegistry> = RefCell::new(DimCacheRegistry::new());
}

/// One `(rel_hash, index_hash)` pair tracked for syscache invalidation.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CDimHashPair {
    pub rel_hash: u32,
    pub index_hash: u32,
}

#[inline]
pub(crate) fn expr_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow().expr_epoch())
}

#[inline]
pub(crate) fn type_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow().type_epoch())
}

#[inline]
pub(crate) fn bump_expr_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow_mut().bump_expr_epoch())
}

#[inline]
pub(crate) fn bump_type_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow_mut().bump_type_epoch())
}

#[inline]
pub(crate) fn dimcache_expr_changed_inner(
    ent_expr_epoch: u64,
    ent_type_epoch: u64,
    type_sensitive: bool,
) -> bool {
    DIM_CACHE.with(|c| {
        c.borrow()
            .expr_changed(ent_expr_epoch, ent_type_epoch, type_sensitive)
    })
}

pub(crate) fn dimcache_inval_inner(hash: u32) -> Vec<*mut c_void> {
    DIM_CACHE.with(|c| {
        c.borrow_mut()
            .invalidate(hash)
            .into_iter()
            .map(|p| p as *mut c_void)
            .collect()
    })
}

pub(crate) fn dimcache_find_live_inner(key: &str) -> *mut c_void {
    DIM_CACHE.with(|c| {
        c.borrow()
            .find_live(key)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

pub(crate) fn dimcache_retire_key_inner(key: &str) -> (Vec<*mut c_void>, Vec<*mut c_void>) {
    let (dead, drops) = DIM_CACHE.with(|c| c.borrow_mut().retire_by_key(key));
    (
        dead.into_iter().map(|p| p as *mut c_void).collect(),
        drops.into_iter().map(|p| p as *mut c_void).collect(),
    )
}

pub(crate) fn dimcache_publish_inner(
    ent_ptr: *mut c_void,
    cx_ptr: *mut c_void,
    key: &str,
    used: u64,
    hashes: &[CDimHashPair],
) {
    let hvec = hashes.iter().map(|p| (p.rel_hash, p.index_hash)).collect();
    DIM_CACHE.with(|c| {
        c.borrow_mut().publish(DimCacheEntry {
            ent_ptr: ent_ptr as usize,
            cx_ptr: cx_ptr as usize,
            key: key.to_owned(),
            used,
            pins: 0,
            dead: false,
            stale: false,
            hashes: hvec,
        });
    });
}

#[inline]
pub(crate) fn dimcache_pin_inner(ent_ptr: *mut c_void, tick: u64) -> c_int {
    DIM_CACHE.with(|c| c.borrow_mut().pin(ent_ptr as usize, tick).unwrap_or(0) as c_int)
}

#[inline]
pub(crate) fn dimcache_unpin_inner(
    ent_ptr: *mut c_void,
    c_dead: bool,
    tick: u64,
    pins_out: &mut i32,
) -> *mut c_void {
    let (drop_cx, pins) = DIM_CACHE.with(|c| c.borrow_mut().unpin(ent_ptr as usize, c_dead, tick));
    *pins_out = pins as i32;
    drop_cx.map_or(ptr::null_mut(), |cx| cx as *mut c_void)
}

#[inline]
pub(crate) fn dimcache_oldest_inner() -> u64 {
    DIM_CACHE.with(|c| c.borrow().oldest_unpinned_used())
}

#[inline]
pub(crate) fn dimcache_evict_one_inner() -> *mut c_void {
    DIM_CACHE.with(|c| {
        c.borrow_mut()
            .evict_oldest_unpinned()
            .map_or(ptr::null_mut(), |cx| cx as *mut c_void)
    })
}
