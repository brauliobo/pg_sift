use crate::f2::storage::abi::base::{
    CSecDirEntry, sift_f2d_colz_available, sift_f2d_colz_bound, sift_f2d_colz_compress,
    sift_f2d_colz_decompress, sift_f2d_rel_locator,
};
use crate::host::{
    CCacheKind, sift_cache_limit_bytes, sift_cache_register, sift_cache_room, sift_cache_tick,
};
use crate::pg::externs::{sift_f2_inval_hits, sift_f2_invalidator_register, sift_f2_rel_hash};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_f2_part::sec_comp::{SfbsBlockCache, SfbsBlockKey, sfbs_blk_cache_budget};
use sift_f2_wire::tags::SIFT_SEC_BLOCK_SIZE;
use sift_host::SiftError;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_table::common::SyncCacheKind;

const HOT_BLK_BYTES_MAX: usize = SIFT_SEC_BLOCK_SIZE as usize;
const HOT_BLK_MIN_BUDGET: usize = 2 * HOT_BLK_BYTES_MAX;
const WHOLE_SEC_BLK_IDX: u32 = u32::MAX;
const LZ4_MIN_RAW_BYTES: usize = 1024;
const LZ4_SCRATCH_MAX_CAP: usize = HOT_BLK_BYTES_MAX + 2048;

struct HotSfbsBlock {
    key: SfbsBlockKey,
    rel_hash: u32,
    tick: u64,
    data: Vec<u8>,
}

sift_pg_base::pg_backend_local! {
    static SFBS_BLK_CACHE: RefCell<SfbsBlockCache> = RefCell::new(SfbsBlockCache::new());
    static SFBS_BLK_CACHE_HOOKED: Cell<bool> = const { Cell::new(false) };
    static HOT_BLK: Cell<Option<HotSfbsBlock>> = const { Cell::new(None) };
    static HOT_BLK_BYTES: Cell<usize> = const { Cell::new(0) };
    static HOT_BLK_TICK: Cell<u64> = const { Cell::new(u64::MAX) };
    static HOT_BLK_GEN: Cell<u64> = const { Cell::new(0) };
    static LZ4_COMP_SCRATCH: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

fn lz4_compress_block(raw: &[u8]) -> Option<Box<[u8]>> {
    if raw.len() < LZ4_MIN_RAW_BYTES {
        return None;
    }
    let alg = c_int::from(SIFT_CC_ALG_LZ4);
    if !sift_f2d_colz_available(alg) {
        return None;
    }
    let bound = sift_f2d_colz_bound(alg, raw.len());
    if bound == 0 {
        return None;
    }
    let mut scratch = LZ4_COMP_SCRATCH.with(Cell::take);
    if scratch.len() < bound {
        scratch.resize(bound, 0);
    }
    let clen = unsafe {
        sift_f2d_colz_compress(alg, 0, raw.as_ptr(), raw.len(), scratch.as_mut_ptr(), bound)
    };
    let max_useful = raw.len().saturating_mul(3) / 4;
    let out = if clen > 0 && clen <= max_useful {
        Some(scratch[..clen].to_vec().into_boxed_slice())
    } else {
        None
    };
    if scratch.capacity() <= LZ4_SCRATCH_MAX_CAP {
        LZ4_COMP_SCRATCH.with(|slot| slot.set(scratch));
    }
    out
}

fn lz4_decompress_block(comp: &[u8], dst: &mut [u8]) -> bool {
    unsafe {
        sift_f2d_colz_decompress(
            c_int::from(SIFT_CC_ALG_LZ4),
            comp.as_ptr(),
            comp.len(),
            dst.as_mut_ptr(),
            dst.len(),
        )
    }
}

#[inline]
fn hot_clear() {
    HOT_BLK_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    HOT_BLK.with(|h| h.set(None));
    HOT_BLK_BYTES.with(|b| b.set(0));
    HOT_BLK_TICK.with(|t| t.set(u64::MAX));
}

#[inline]
fn lru_budget(budget: usize) -> usize {
    if budget >= HOT_BLK_MIN_BUDGET {
        budget - HOT_BLK_BYTES_MAX
    } else {
        if HOT_BLK_BYTES.with(Cell::get) != 0 {
            hot_clear();
        }
        budget
    }
}

struct HotBlockGuard {
    slot: Option<HotSfbsBlock>,
    epoch: u64,
}

impl HotBlockGuard {
    #[inline]
    fn take() -> Self {
        let epoch = HOT_BLK_GEN.with(Cell::get);
        let slot = HOT_BLK.with(Cell::take);
        Self { slot, epoch }
    }
}

impl Drop for HotBlockGuard {
    fn drop(&mut self) {
        let slot = self.slot.take();
        if HOT_BLK_GEN.with(Cell::get) == self.epoch {
            if let Some(ref h) = slot {
                HOT_BLK_BYTES.with(|b| b.set(h.data.len()));
                HOT_BLK_TICK.with(|t| t.set(h.tick));
            } else {
                HOT_BLK_BYTES.with(|b| b.set(0));
                HOT_BLK_TICK.with(|t| t.set(u64::MAX));
            }
            HOT_BLK.with(|h| h.set(slot));
        }
    }
}

type CacheCtx = *mut c_void;

unsafe extern "C" fn sfbs_blk_cache_oldest_cb(_ctx: CacheCtx) -> u64 {
    let lru_old = SFBS_BLK_CACHE.with(|c| c.borrow().oldest_tick());
    lru_old.min(HOT_BLK_TICK.with(Cell::get))
}

unsafe extern "C" fn sfbs_blk_cache_evict_one_cb(_ctx: CacheCtx) -> bool {
    if SFBS_BLK_CACHE.with(|c| c.borrow_mut().evict_one()) {
        return true;
    }
    if HOT_BLK_BYTES.with(Cell::get) != 0 {
        hot_clear();
        return true;
    }
    false
}

unsafe extern "C" fn sfbs_blk_cache_evict_all_cb(_ctx: CacheCtx) {
    hot_clear();
    LZ4_COMP_SCRATCH.with(|s| s.set(Vec::new()));
    SFBS_BLK_CACHE.with(|c| c.borrow_mut().clear());
}

unsafe extern "C" fn sfbs_blk_cache_bytes_cb(_ctx: CacheCtx) -> usize {
    SFBS_BLK_CACHE.with(|c| c.borrow().total_bytes()) + HOT_BLK_BYTES.with(Cell::get)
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
    if hashvalue == 0 {
        hot_clear();
    } else if let Some(hot) = HOT_BLK.with(Cell::take) {
        if unsafe { sift_f2_inval_hits(hot.rel_hash, hashvalue) } {
            hot_clear();
        } else {
            HOT_BLK.with(|h| h.set(Some(hot)));
        }
    } else {
        // HOT_BLK may be checked out by a live HotBlockGuard; clear accounting
        // alongside the epoch bump so Drop does not leave HOT_BLK_BYTES/TICK stale.
        hot_clear();
    }
    SFBS_BLK_CACHE.with(|c| {
        c.borrow_mut()
            .invalidate_rel(hashvalue, |rel_hash, hv| unsafe {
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
        hot_clear();
        LZ4_COMP_SCRATCH.with(|s| s.set(Vec::new()));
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
        let part = &*part;
        if part.read_uncached {
            return None;
        }
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        Some(SfbsBlockKey {
            spc_oid: loc.spc_oid,
            db_oid: loc.db_oid,
            rel_number: loc.rel_number,
            header_blk: part.header_blk,
            part_id: part.hdr.part_id,
            part_gen: part.hdr.part_gen,
            sec_off: sec.off,
            sec_tag: sec.tag,
            blk_idx: 0,
        })
    }
}

#[inline]
pub(super) fn get_slice(key: &SfbsBlockKey, in_blk: usize, dst: &mut [u8], budget: usize) -> bool {
    let guard = HotBlockGuard::take();
    if let Some(ref hot) = guard.slot
        && hot.key == *key
        && let Some(end) = in_blk.checked_add(dst.len())
        && end <= hot.data.len()
    {
        dst.copy_from_slice(&hot.data[in_blk..end]);
        return true;
    }
    drop(guard);
    let eff_budget = lru_budget(budget);
    SFBS_BLK_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.get_slice_with(key, in_blk, dst, eff_budget, lz4_decompress_block) {
            cache.set_head_tick(sift_cache_tick());
            true
        } else {
            false
        }
    })
}

fn try_compress_for_lru(raw: &[u8], eff_budget: usize) -> Option<Box<[u8]>> {
    let over_half = SFBS_BLK_CACHE.with(|c| c.borrow().total_bytes() >= eff_budget / 2);
    if over_half {
        lz4_compress_block(raw)
    } else {
        None
    }
}

fn insert_lru_entry(
    key: SfbsBlockKey,
    rel_hash: u32,
    raw_len: usize,
    comp: Option<Box<[u8]>>,
    raw_fn: impl FnOnce() -> Box<[u8]>,
    eff_budget: usize,
    tick: u64,
) {
    SFBS_BLK_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if let Some(boxed_comp) = comp {
            cache.insert_compressed_tick_with(
                key,
                rel_hash,
                raw_len,
                boxed_comp,
                eff_budget,
                tick,
                lz4_compress_block,
            );
        } else {
            cache.insert_tick_with(
                key,
                rel_hash,
                raw_fn(),
                eff_budget,
                tick,
                lz4_compress_block,
            );
        }
    });
}

unsafe fn store_decoded_hot(
    rel: *mut HostRel,
    key: SfbsBlockKey,
    data: Vec<u8>,
    eff_budget: usize,
    had_slot: bool,
    guard: &mut HotBlockGuard,
) {
    let rel_hash = unsafe { sift_f2_rel_hash(rel) };
    ensure_registered();
    let comp = try_compress_for_lru(&data, eff_budget);
    let lru_bytes = comp.as_ref().map_or(data.len(), |c| c.len());
    let room_need = if had_slot {
        lru_bytes
    } else {
        lru_bytes.max(data.len())
    };
    let can_cache_lru = unsafe { sift_cache_room(room_need) };
    let tick = sift_cache_tick();
    if can_cache_lru {
        insert_lru_entry(
            key,
            rel_hash,
            data.len(),
            comp,
            || data.clone().into_boxed_slice(),
            eff_budget,
            tick,
        );
    }
    if had_slot || can_cache_lru {
        guard.slot = Some(HotSfbsBlock {
            key,
            rel_hash,
            tick,
            data,
        });
    }
}

/// Zero-copy access to a single decoded `SFBS` block via the backend-local hot
/// MRU slot (backed by `SFBS_BLK_CACHE`). Returns `Ok(None)` when the budget is
/// too tight for the hot slot so the caller can use its standard path.
pub(super) unsafe fn with_cached_block<T>(
    rel: *mut HostRel,
    key: SfbsBlockKey,
    blk_raw: usize,
    budget: usize,
    decode: impl FnOnce(&mut [u8]) -> Result<(), SiftError>,
    f: impl FnOnce(&[u8]) -> Result<T, SiftError>,
) -> Result<Option<(T, bool)>, SiftError> {
    if budget < HOT_BLK_MIN_BUDGET || blk_raw == 0 || blk_raw > HOT_BLK_BYTES_MAX {
        return Ok(None);
    }
    let eff_budget = budget - HOT_BLK_BYTES_MAX;
    let mut guard = HotBlockGuard::take();
    if let Some(ref hot) = guard.slot
        && hot.key == key
        && hot.data.len() == blk_raw
    {
        let out = f(&hot.data)?;
        return Ok(Some((out, true)));
    }
    let had_slot = guard.slot.is_some();
    let mut data = guard
        .slot
        .take()
        .map_or_else(|| Vec::with_capacity(blk_raw), |h| h.data);
    if data.len() < blk_raw {
        data.resize(blk_raw, 0);
    } else {
        data.truncate(blk_raw);
    }
    let lru_hit = SFBS_BLK_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.get_slice_with(
            &key,
            0,
            &mut data[..blk_raw],
            eff_budget,
            lz4_decompress_block,
        ) {
            let tick = sift_cache_tick();
            cache.set_head_tick(tick);
            Some(tick)
        } else {
            None
        }
    });
    if let Some(tick) = lru_hit {
        let out = f(&data[..blk_raw])?;
        if had_slot
            || unsafe {
                ensure_registered();
                sift_cache_room(blk_raw)
            }
        {
            guard.slot = Some(HotSfbsBlock {
                key,
                rel_hash: unsafe { sift_f2_rel_hash(rel) },
                tick,
                data,
            });
        }
        return Ok(Some((out, true)));
    }
    decode(&mut data[..blk_raw])?;
    let out = f(&data[..blk_raw])?;
    unsafe { store_decoded_hot(rel, key, data, eff_budget, had_slot, &mut guard) };
    Ok(Some((out, false)))
}

/// Zero-copy access to a decoded non-blocked compressed section (`<= 64 KiB`)
/// via `HOT_BLK` + `SFBS_BLK_CACHE` keyed with `blk_idx = u32::MAX`.
pub(super) unsafe fn with_cached_section<T>(
    rel: *mut HostRel,
    mut key: SfbsBlockKey,
    budget: usize,
    decode: impl FnOnce(&mut Vec<u8>) -> Result<bool, SiftError>,
    f: impl FnOnce(&[u8]) -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    if budget < HOT_BLK_MIN_BUDGET {
        return Ok(None);
    }
    key.blk_idx = WHOLE_SEC_BLK_IDX;
    let eff_budget = budget - HOT_BLK_BYTES_MAX;
    let mut guard = HotBlockGuard::take();
    if let Some(ref hot) = guard.slot
        && hot.key == key
    {
        return Ok(Some(f(&hot.data)?));
    }
    let had_slot = guard.slot.is_some();
    let mut data = guard.slot.take().map_or_else(Vec::new, |h| h.data);
    let lru_hit = SFBS_BLK_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.get_into_vec_with(&key, &mut data, eff_budget, lz4_decompress_block) {
            let tick = sift_cache_tick();
            cache.set_head_tick(tick);
            Some(tick)
        } else {
            None
        }
    });
    if let Some(tick) = lru_hit {
        let out = f(&data)?;
        if had_slot
            || unsafe {
                ensure_registered();
                sift_cache_room(data.len())
            }
        {
            guard.slot = Some(HotSfbsBlock {
                key,
                rel_hash: unsafe { sift_f2_rel_hash(rel) },
                tick,
                data,
            });
        }
        return Ok(Some(out));
    }
    if !decode(&mut data)? || data.is_empty() || data.len() > HOT_BLK_BYTES_MAX {
        return Ok(None);
    }
    let out = f(&data)?;
    unsafe { store_decoded_hot(rel, key, data, eff_budget, had_slot, &mut guard) };
    Ok(Some(out))
}

#[inline]
pub(super) unsafe fn insert_block(
    rel: *mut HostRel,
    key: SfbsBlockKey,
    data: Box<[u8]>,
    budget: usize,
) {
    let eff_budget = lru_budget(budget);
    if eff_budget == 0 || data.is_empty() || data.len() > eff_budget {
        return;
    }
    ensure_registered();
    let comp = try_compress_for_lru(&data, eff_budget);
    let lru_bytes = comp.as_ref().map_or(data.len(), |c| c.len());
    if !unsafe { sift_cache_room(lru_bytes) } {
        return;
    }
    let rel_hash = unsafe { sift_f2_rel_hash(rel) };
    let tick = sift_cache_tick();
    let raw_len = data.len();
    insert_lru_entry(key, rel_hash, raw_len, comp, || data, eff_budget, tick);
}
