#[cfg(feature = "host-pg")]
use crate::dml::core_orch::F1TblRel;
#[cfg(feature = "host-pg")]
use core::cell::RefCell;
#[cfg(feature = "host-pg")]
use core::ptr::NonNull;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, HostRel};
#[cfg(feature = "host-pg")]
use sift_table_f1::relcache::{F1RelCache, F1RelXactPlan};
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone)]
struct CachedTblRel(NonNull<F1TblRel>);
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone)]
struct CachedRelCxt(NonNull<HostMemCtx>);
#[cfg(feature = "host-pg")]
struct F1HostRelCache {
    cache: F1RelCache<CachedTblRel, CachedRelCxt>,
    drain: F1RelXactPlan<CachedTblRel, CachedRelCxt>,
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
pub(crate) fn relcache_lookup(
    _rel: &HostRel,
    relid: u32,
    relnumber: u32,
    has_amcache: bool,
    tick: u64,
) -> Option<&F1TblRel> {
    let entry = F1_REL_CACHE.with(|c| c.borrow_mut().cache.lookup_or_retire(relid, relnumber, has_amcache, tick))?;
    // SAFETY: live relcache entries stay valid until transaction end retirement.
    Some(unsafe { entry.0.as_ref() })
}
#[cfg(feature = "host-pg")]
/// # Safety
/// The backend owns both allocations until the cache retires the entry.
/// The state must live in this context and belong to this relation.
pub(crate) unsafe fn relcache_install(relid: u32, relnumber: u32, tick: u64, st: &F1TblRel, cxt: &HostMemCtx) {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut().cache.install(
            relid,
            relnumber,
            tick,
            CachedTblRel(NonNull::from_ref(st)),
            CachedRelCxt(NonNull::from_ref(cxt)),
        );
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_mark_invalid(relid: u32) {
    F1_REL_CACHE.with(|c| {
        let _ = c.borrow_mut().cache.mark_invalid(relid);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn relcache_xact_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let plan = h.cache.on_xact_end();
        h.drain.delete_cxts.extend(plan.delete_cxts);
        h.drain.keep_states.extend(plan.keep_states);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn relcache_exit_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let cxts = h.cache.drain_all_on_exit();
        h.drain.delete_cxts.extend(cxts);
        h.drain.keep_states.clear();
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn relcache_drain_deleted() {
    while let Some(cxt) = F1_REL_CACHE.with(|c| c.borrow_mut().drain.delete_cxts.pop()) {
        // SAFETY: `cxt` is an expired `F1TblRel` context popped from the delete queue.
        drop(unsafe { crate::dml::c_prims::mcxt_delete(cxt.0.as_ptr()) });
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn relcache_drain_kept(mut visit: impl FnMut(&F1TblRel)) {
    while let Some(st) = F1_REL_CACHE.with(|c| c.borrow_mut().drain.keep_states.pop()) {
        // SAFETY: kept relcache states remain live throughout the end-of-transaction pass.
        visit(unsafe { st.0.as_ref() });
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn relcache_oldest() -> u64 {
    F1_REL_CACHE.with(|c| c.borrow().cache.oldest_evictable_tick(|t| crate::host::sift_cache_used_in_xact(t)))
}
#[cfg(feature = "host-pg")]
pub(crate) fn relcache_evict() -> bool {
    let Some(cxt) =
        F1_REL_CACHE.with(|c| c.borrow_mut().cache.evict_oldest(|t| crate::host::sift_cache_used_in_xact(t)))
    else {
        return false;
    };
    // SAFETY: `cxt` is an evictable relcache context not used in this transaction.
    unsafe { crate::host::sift_cache_delete_context(cxt.0.as_ptr()) };
    true
}
