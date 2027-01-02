use super::cache::DimEnt;
use core::cell::RefCell;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_agg_vexpr::dim_cache::{DimCacheEntry, DimCacheRegistry};
use sift_pg_base::pg::borrow::PgRef;
sift_pg_base::pg_backend_local! {
    static DIM_CACHE: RefCell<DimCacheRegistry> = RefCell::new(DimCacheRegistry::new());
}
pub(super) fn dimcache_retire_key_inner(key: &str) -> (Vec<PgRef<'_, DimEnt>>, Vec<PgRef<'_, HostMemCtx>>) {
    let (dead, drops) = DIM_CACHE.with(|c| c.borrow_mut().retire_by_key(key));
    // SAFETY: `DIM_CACHE` stores live backend-local `DimEnt` and `HostMemCtx` pointers.
    unsafe {
        (
            dead.into_iter().filter_map(|p| PgRef::from_raw(p as *const _)).collect(),
            drops.into_iter().filter_map(|p| PgRef::from_raw(p as *const _)).collect(),
        )
    }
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
pub(super) fn dimcache_inval_inner(hash: u32) {
    DIM_CACHE.with(|c| {
        for entry in c.borrow_mut().invalidate(hash) {
            unsafe { (*(entry as *mut DimEnt)).stale = true };
        }
    })
}
pub(super) fn dimcache_find_live_inner(key: &str) -> Option<PgRef<'_, DimEnt>> {
    DIM_CACHE.with(|c| c.borrow().find_live(key).and_then(|p| unsafe { PgRef::from_raw(p as *const DimEnt) }))
}
pub fn dimcache_oldest_inner() -> u64 {
    DIM_CACHE.with(|c| c.borrow().oldest_unpinned_used())
}
pub(super) fn dimcache_evict_one_inner() -> bool {
    let Some(cx) = DIM_CACHE.with(|c| c.borrow_mut().evict_oldest_unpinned()) else {
        return false;
    };
    unsafe { crate::hooks::cachebudget_ops_sift_cache_delete_context(cx as *mut HostMemCtx) };
    true
}
