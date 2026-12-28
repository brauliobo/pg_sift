use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_agg_vexpr::dim_cache::{DimCacheEntry, DimCacheRegistry};
sift_pg_base::pg_backend_local! {
    static DIM_CACHE: RefCell<DimCacheRegistry> = RefCell::new(DimCacheRegistry::new());
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CDimHashPair {
    pub rel_hash: u32,
    pub index_hash: u32,
}
#[inline]
pub fn expr_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow().expr_epoch())
}
#[inline]
pub fn type_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow().type_epoch())
}
#[inline]
pub fn bump_expr_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow_mut().bump_expr_epoch())
}
#[inline]
pub fn bump_type_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow_mut().bump_type_epoch())
}
#[inline]
pub fn dimcache_expr_changed_inner(
    ent_expr_epoch: u64,
    ent_type_epoch: u64,
    type_sensitive: bool,
) -> bool {
    DIM_CACHE.with(|c| {
        c.borrow()
            .expr_changed(ent_expr_epoch, ent_type_epoch, type_sensitive)
    })
}
pub fn dimcache_inval_inner(hash: u32) -> Vec<*mut sift_abi::PgNode> {
    DIM_CACHE.with(|c| {
        c.borrow_mut()
            .invalidate(hash)
            .into_iter()
            .map(|p| (p as *mut u8).cast())
            .collect()
    })
}
pub fn dimcache_find_live_inner(key: &str) -> *mut sift_abi::PgNode {
    (DIM_CACHE.with(|c| {
        c.borrow()
            .find_live(key)
            .map_or(ptr::null_mut(), |p| p as *mut u8)
    }))
    .cast()
}
pub fn dimcache_retire_key_inner(
    key: &str,
) -> (Vec<*mut sift_abi::PgNode>, Vec<*mut sift_abi::PgNode>) {
    let (dead, drops) = DIM_CACHE.with(|c| c.borrow_mut().retire_by_key(key));
    (
        dead.into_iter().map(|p| (p as *mut u8).cast()).collect(),
        drops.into_iter().map(|p| (p as *mut u8).cast()).collect(),
    )
}
pub fn dimcache_publish_inner(
    ent_ptr: *mut sift_abi::PgNode,
    cx_ptr: *mut sift_abi::PgNode,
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
pub fn dimcache_pin_inner(ent_ptr: *mut sift_abi::PgNode, tick: u64) -> c_int {
    DIM_CACHE.with(|c| c.borrow_mut().pin(ent_ptr as usize, tick).unwrap_or(0) as c_int)
}
#[inline]
pub fn dimcache_unpin_inner(
    ent_ptr: *mut sift_abi::PgNode,
    c_dead: bool,
    tick: u64,
    pins_out: &mut i32,
) -> *mut sift_abi::PgNode {
    let (drop_cx, pins) = DIM_CACHE.with(|c| c.borrow_mut().unpin(ent_ptr as usize, c_dead, tick));
    *pins_out = pins as i32;
    drop_cx.map_or(ptr::null_mut(), |cx| (cx as *mut u8).cast())
}
#[inline]
pub fn dimcache_oldest_inner() -> u64 {
    DIM_CACHE.with(|c| c.borrow().oldest_unpinned_used())
}
#[inline]
pub fn dimcache_evict_one_inner() -> *mut sift_abi::PgNode {
    (DIM_CACHE.with(|c| {
        c.borrow_mut()
            .evict_oldest_unpinned()
            .map_or(ptr::null_mut(), |cx| cx as *mut u8)
    }))
    .cast()
}
