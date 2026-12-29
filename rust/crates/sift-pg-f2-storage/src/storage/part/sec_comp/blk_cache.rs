use crate::f2::storage::abi::base::{CSecDirEntry, sift_f2d_rel_locator};
use crate::host::{
    CCacheKind, sift_cache_limit_bytes, sift_cache_register, sift_cache_room, sift_cache_tick,
};
use crate::pg::externs::{sift_f2_inval_hits, sift_f2_invalidator_register, sift_f2_rel_hash};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_part::sec_comp::{SfbsBlockCache, SfbsBlockKey, sfbs_blk_cache_budget};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_table::common::SyncCacheKind;

sift_pg_base::pg_backend_local! {
    static SFBS_BLK_CACHE: RefCell<SfbsBlockCache> = RefCell::new(SfbsBlockCache::new());
    static SFBS_BLK_CACHE_HOOKED: Cell<bool> = const { Cell::new(false) };
}

type CacheCtx = *mut c_void;

unsafe extern "C" fn sfbs_blk_cache_oldest_cb(_ctx: CacheCtx) -> u64 {
    SFBS_BLK_CACHE.with(|c| c.borrow().oldest_tick())
}

unsafe extern "C" fn sfbs_blk_cache_evict_one_cb(_ctx: CacheCtx) -> bool {
    SFBS_BLK_CACHE.with(|c| c.borrow_mut().evict_one())
}

unsafe extern "C" fn sfbs_blk_cache_evict_all_cb(_ctx: CacheCtx) {
    SFBS_BLK_CACHE.with(|c| c.borrow_mut().clear());
}

unsafe extern "C" fn sfbs_blk_cache_bytes_cb(_ctx: CacheCtx) -> usize {
    SFBS_BLK_CACHE.with(|c| c.borrow().total_bytes())
}

static SFBS_BLK_CACHE_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"f2_sfbs_blocks".as_ptr(),
    oldest: Some(sfbs_blk_cache_oldest_cb),
    evict_one: Some(sfbs_blk_cache_evict_one_cb),
    evict_all: Some(sfbs_blk_cache_evict_all_cb),
    counts: ptr::null_mut(),
    bytes: Some(sfbs_blk_cache_bytes_cb),
    ctx: ptr::null_mut(),
});

unsafe extern "C" fn sfbs_blk_cache_inval_cb(hashvalue: u32) {
    SFBS_BLK_CACHE.with(|c| {
        c.borrow_mut().invalidate_rel(hashvalue, |rel_hash, hv| unsafe {
            sift_f2_inval_hits(rel_hash, hv)
        });
    });
}

#[inline]
fn ensure_registered() {
    SFBS_BLK_CACHE_HOOKED.with(|hooked| {
        if !hooked.get() {
            unsafe {
                sift_f2_invalidator_register(sfbs_blk_cache_inval_cb);
                sift_cache_register(&SFBS_BLK_CACHE_KIND.0);
            }
            hooked.set(true);
        }
    });
}

#[inline]
pub(super) fn current_budget() -> usize {
    let budget = sfbs_blk_cache_budget(sift_cache_limit_bytes());
    if budget == 0 {
        SFBS_BLK_CACHE.with(|c| c.borrow_mut().clear());
    }
    budget
}

#[inline]
pub(super) unsafe fn key_prefix(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: &CSecDirEntry,
) -> Option<SfbsBlockKey> {
    if rel.is_null() || part.is_null() {
        return None;
    }
    unsafe {
        if (*part).read_uncached {
            return None;
        }
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        Some(SfbsBlockKey {
            spc_oid: loc.spc_oid,
            db_oid: loc.db_oid,
            rel_number: loc.rel_number,
            header_blk: (*part).header_blk,
            part_id: (*part).hdr.part_id,
            part_gen: (*part).hdr.part_gen,
            sec_off: sec.off,
            sec_tag: sec.tag,
            blk_idx: 0,
        })
    }
}

#[inline]
pub(super) fn get_slice(
    key: &SfbsBlockKey,
    in_blk: usize,
    dst: &mut [u8],
    budget: usize,
) -> bool {
    let hit = SFBS_BLK_CACHE.with(|c| c.borrow_mut().get_slice(key, in_blk, dst, budget));
    if hit {
        let tick = sift_cache_tick();
        SFBS_BLK_CACHE.with(|c| c.borrow_mut().set_head_tick(tick));
    }
    hit
}

#[inline]
pub(super) unsafe fn insert_block(
    rel: *mut HostRel,
    key: SfbsBlockKey,
    data: Box<[u8]>,
    budget: usize,
) {
    if budget == 0 || data.is_empty() || data.len() > budget {
        return;
    }
    ensure_registered();
    if !unsafe { sift_cache_room(data.len()) } {
        return;
    }
    let rel_hash = unsafe { sift_f2_rel_hash(rel) };
    let tick = sift_cache_tick();
    SFBS_BLK_CACHE.with(|c| c.borrow_mut().insert_tick(key, rel_hash, data, budget, tick));
}
