use crate::f2::storage::tier::obj::SiftTierPartRefC;
use core::cell::RefCell;
use std::sync::Arc;
type TierRefsCache = sift_f2_tier::refs_cache::TierRefsCache<SiftTierPartRefC>;
sift_pg_base::pg_backend_local! {
    static TIER_REFS_CACHE: RefCell<TierRefsCache> = const { RefCell::new(TierRefsCache::new()) };
}
pub(crate) fn refs_cache_get(spc: u32, db: u32, rel: u32, dir_gen: u64, n: usize) -> Option<Arc<[SiftTierPartRefC]>> {
    TIER_REFS_CACHE.with(|c| c.borrow_mut().find_match(spc, db, rel, dir_gen, n))
}
pub(crate) fn refs_cache_put(spc: u32, db: u32, rel: u32, dir_gen: u64, refs: Arc<[SiftTierPartRefC]>) {
    TIER_REFS_CACHE.with(|c| c.borrow_mut().store(spc, db, rel, dir_gen, refs))
}
pub(crate) fn refs_cache_find(
    spc: u32,
    db: u32,
    rel: u32,
    dir_gen: u64,
    n: usize,
    part_gens: &[u64],
    refs_out: &mut [SiftTierPartRefC],
    found_out: &mut [bool],
) -> Option<usize> {
    TIER_REFS_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let slice = cache.find_match(spc, db, rel, dir_gen, n)?;
        let mut nfound = 0usize;
        for (i, &pg) in part_gens.iter().enumerate() {
            if let Ok(idx) = slice.binary_search_by_key(&pg, |r| r.part_gen) {
                refs_out[i] = slice[idx];
                found_out[i] = true;
                nfound += 1;
            } else {
                found_out[i] = false;
            }
        }
        Some(nfound)
    })
}
pub fn refs_cache_forget(spc: u32, db: u32, rel: u32, clear_all: bool) {
    TIER_REFS_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if clear_all {
            cache.clear();
        } else {
            cache.forget(spc, db, rel);
        }
    });
}
