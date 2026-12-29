use crate::f2::storage::abi::base::{CSecDirEntry, sift_f2d_rel_locator};
use crate::host::sift_cache_limit_bytes;
use crate::pg::externs::{sift_f2_inval_hits, sift_f2_invalidator_register, sift_f2_rel_hash};
use core::cell::{Cell, RefCell};
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_part::sec_comp::{SfbsBlockCache, SfbsBlockKey, sfbs_blk_cache_budget};
use sift_pg_col::host::types::CSiftPart;

sift_pg_base::pg_backend_local! {
    static SFBS_BLK_CACHE: RefCell<SfbsBlockCache> = RefCell::new(SfbsBlockCache::new());
    static SFBS_BLK_CACHE_INVAL_HOOKED: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn sfbs_blk_cache_inval_cb(hashvalue: u32) {
    SFBS_BLK_CACHE.with(|c| {
        c.borrow_mut().invalidate_rel(hashvalue, |rel_hash, hv| unsafe {
            sift_f2_inval_hits(rel_hash, hv)
        });
    });
}

#[inline]
fn ensure_inval_hook() {
    SFBS_BLK_CACHE_INVAL_HOOKED.with(|hooked| {
        if !hooked.get() {
            unsafe { sift_f2_invalidator_register(sfbs_blk_cache_inval_cb) };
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
    SFBS_BLK_CACHE.with(|c| c.borrow_mut().get_slice(key, in_blk, dst, budget))
}

#[inline]
pub(super) unsafe fn insert_block(
    rel: *mut HostRel,
    key: SfbsBlockKey,
    data: Box<[u8]>,
    budget: usize,
) {
    if budget == 0 {
        return;
    }
    ensure_inval_hook();
    let rel_hash = unsafe { sift_f2_rel_hash(rel) };
    SFBS_BLK_CACHE.with(|c| c.borrow_mut().insert(key, rel_hash, data, budget));
}
