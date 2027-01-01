use super::cache::DimEnt;
use core::cell::RefCell;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::{HostMemCtx, PgNode};
use sift_agg_vexpr::dim_cache::{DimCacheEntry, DimCacheRegistry};
sift_pg_base::pg_backend_local! {
    static DIM_CACHE: RefCell<DimCacheRegistry> = RefCell::new(DimCacheRegistry::new());
}
pub fn dimcache_retire_key_inner(key: &str) -> (Vec<*mut PgNode>, Vec<*mut PgNode>) {
    let (dead, drops) = DIM_CACHE.with(|c| c.borrow_mut().retire_by_key(key));
    (
        dead.into_iter().map(|p| (p as *mut u8).cast()).collect(),
        drops.into_iter().map(|p| (p as *mut u8).cast()).collect(),
    )
}
pub(super) fn dimcache_publish_inner(entry: &DimEnt) {
    let hashes = if entry.stamps.is_empty() {
        vec![(entry.rel_hash, entry.index_hash)]
    } else {
        entry.stamps.iter().map(|s| (s.rel_hash, s.index_hash)).collect()
    };
    let record = DimCacheEntry {
        ent_ptr: ptr::from_ref(entry) as usize,
        cx_ptr: entry.cx.map_or(0, |cx| cx.as_ptr() as usize),
        key: entry.key.clone(),
        used: entry.used,
        pins: 0,
        dead: false,
        stale: false,
        hashes,
    };
    DIM_CACHE.with(|c| c.borrow_mut().publish(record));
}
pub(super) fn dimcache_pin_inner(entry: &DimEnt, tick: u64) -> i32 {
    DIM_CACHE.with(|c| c.borrow_mut().pin(ptr::from_ref(entry) as usize, tick).unwrap_or(0) as i32)
}
pub(super) fn dimcache_unpin_inner(entry: &DimEnt, tick: u64) -> (Option<NonNull<HostMemCtx>>, i32) {
    let (drop_cx, pins) = DIM_CACHE.with(|c| c.borrow_mut().unpin(ptr::from_ref(entry) as usize, entry.dead, tick));
    (drop_cx.and_then(|cx| NonNull::new(cx as *mut HostMemCtx)), pins as i32)
}
pub fn expr_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow().expr_epoch())
}
pub fn type_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow().type_epoch())
}
pub fn bump_expr_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow_mut().bump_expr_epoch())
}
pub fn bump_type_epoch() -> u64 {
    DIM_CACHE.with(|c| c.borrow_mut().bump_type_epoch())
}
pub fn dimcache_expr_changed_inner(ent_expr_epoch: u64, ent_type_epoch: u64, type_sensitive: bool) -> bool {
    DIM_CACHE.with(|c| c.borrow().expr_changed(ent_expr_epoch, ent_type_epoch, type_sensitive))
}
pub fn dimcache_inval_inner(hash: u32) -> Vec<*mut PgNode> {
    DIM_CACHE.with(|c| c.borrow_mut().invalidate(hash).into_iter().map(|p| (p as *mut u8).cast()).collect())
}
pub fn dimcache_find_live_inner(key: &str) -> *mut PgNode {
    (DIM_CACHE.with(|c| c.borrow().find_live(key).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub fn dimcache_oldest_inner() -> u64 {
    DIM_CACHE.with(|c| c.borrow().oldest_unpinned_used())
}
pub fn dimcache_evict_one_inner() -> *mut PgNode {
    (DIM_CACHE.with(|c| c.borrow_mut().evict_oldest_unpinned().map_or(ptr::null_mut(), |cx| cx as *mut u8))).cast()
}
