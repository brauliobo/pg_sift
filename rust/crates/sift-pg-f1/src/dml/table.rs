#[cfg(feature = "host-pg")]
use core::cell::RefCell;
#[cfg(feature = "host-pg")]
use core::ptr::NonNull;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, HostTableState};
#[cfg(feature = "host-pg")]
use sift_table_f1::relcache::{F1RelCache, F1RelXactPlan};
#[cfg(feature = "host-pg")]
struct F1HostRelCache {
    cache: F1RelCache<NonNull<HostTableState>, NonNull<HostMemCtx>>,
    drain: F1RelXactPlan<NonNull<HostTableState>, NonNull<HostMemCtx>>,
}
#[cfg(feature = "host-pg")]
impl Default for F1HostRelCache {
    fn default() -> Self {
        Self { cache: F1RelCache::default(), drain: F1RelXactPlan { delete_cxts: Vec::new(), keep_states: Vec::new() } }
    }
}
#[cfg(feature = "host-pg")]
sift_pg_base::pg_backend_local! {
    static F1_REL_CACHE: RefCell<F1HostRelCache> = RefCell::new(F1HostRelCache::default());
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_lookup(
    relid: u32,
    relnumber: u32,
    has_amcache: bool,
    tick: u64,
) -> Option<NonNull<HostTableState>> {
    F1_REL_CACHE.with(|c| c.borrow_mut().cache.lookup_or_retire(relid, relnumber, has_amcache, tick))
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_install(
    relid: u32,
    relnumber: u32,
    tick: u64,
    st: NonNull<HostTableState>,
    cxt: NonNull<HostMemCtx>,
) {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut().cache.install(relid, relnumber, tick, st, cxt);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_mark_invalid(relid: u32) {
    F1_REL_CACHE.with(|c| {
        let _ = c.borrow_mut().cache.mark_invalid(relid);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_xact_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let plan = h.cache.on_xact_end();
        h.drain.delete_cxts.extend(plan.delete_cxts);
        h.drain.keep_states.extend(plan.keep_states);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_exit_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let cxts = h.cache.drain_all_on_exit();
        h.drain.delete_cxts.extend(cxts);
        h.drain.keep_states.clear();
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_pop_delete() -> Option<NonNull<HostMemCtx>> {
    F1_REL_CACHE.with(|c| c.borrow_mut().drain.delete_cxts.pop())
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_pop_keep() -> Option<NonNull<HostTableState>> {
    F1_REL_CACHE.with(|c| c.borrow_mut().drain.keep_states.pop())
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_oldest() -> u64 {
    F1_REL_CACHE.with(|c| c.borrow().cache.oldest_evictable_tick(|t| crate::host::sift_cache_used_in_xact(t)))
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_evict() -> Option<NonNull<HostMemCtx>> {
    F1_REL_CACHE.with(|c| c.borrow_mut().cache.evict_oldest(|t| crate::host::sift_cache_used_in_xact(t)))
}
