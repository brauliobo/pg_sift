//! Live C-ABI cutover for `src/table/f2/gcache.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::gcache`.

use crate::common::sift_f2_inval_hits;
pub use crate::host::{sift_cache_commit, sift_cache_free, sift_cache_room};
use crate::host::{sift_cache_limit_bytes, sift_cache_scan_bytes, sift_f2_gbuf_ref};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_STR};

use sift_shm::RelFileLocator;
use sift_table_am::chain_cache::CacheRelLocator;
use sift_table_am::gcache::{
    BlockCacheKey, BlockSlot, FrameCacheKey, FrameSlot, GCacheCore, GranuleCacheKey, GranuleSlot,
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct GKey {
    pub locator: RelFileLocator,
    pub part_gen: u64,
    pub header_blk: u32,
    pub granule_id: u32,
    pub schema_hash: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct FKey {
    pub granule: GKey,
    pub col: u32,
    pub frame: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct BKey {
    pub locator: RelFileLocator,
    pub part_gen: u64,
    pub header_blk: u32,
    pub blk: u32,
}

#[allow(unused_imports)]
pub use sift_pg_base::abi::sift_types::CSiftStrCell as CStrCell;

#[inline]
pub(super) fn to_loc(loc: RelFileLocator) -> CacheRelLocator {
    CacheRelLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}

#[inline]
pub(super) fn to_gkey(k: GKey) -> GranuleCacheKey {
    GranuleCacheKey {
        locator: to_loc(k.locator),
        part_gen: k.part_gen,
        header_blk: k.header_blk,
        granule_id: k.granule_id,
        schema_hash: k.schema_hash,
    }
}

#[inline]
pub(super) fn to_fkey(k: FKey) -> FrameCacheKey {
    FrameCacheKey {
        granule: to_gkey(k.granule),
        col: k.col,
        frame: k.frame,
    }
}

#[inline]
pub(super) fn to_bkey(k: BKey) -> BlockCacheKey {
    BlockCacheKey {
        locator: to_loc(k.locator),
        part_gen: k.part_gen,
        header_blk: k.header_blk,
        blk: k.blk,
    }
}

pub(super) type HostGSlot = GranuleSlot<*mut c_void, *const c_void, *mut c_void>;
pub(super) type HostFSlot = FrameSlot<*mut u32, *mut c_char, *mut f64>;
pub(super) type HostBSlot = BlockSlot<*mut c_void>;
pub(super) type HostGCache = GCacheCore<
    *mut c_void,
    *const c_void,
    *mut c_void,
    *mut u32,
    *mut c_char,
    *mut f64,
    *mut c_void,
>;

#[derive(Debug)]
pub struct SiftF2FrameRs {
    pub cx: *mut sift_abi::HostMemCtx,
    pub key: FrameCacheKey,
    pub seen: bool,
    pub valid: bool,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub f8: *mut f64,
}

thread_local! {
    pub(super) static GC: RefCell<HostGCache> = RefCell::new(HostGCache::new());
}

pub(super) use crate::leaf::cache::gc_b_drop_unkept;
pub(super) use crate::leaf::cache::gc_b_init as sift_r3_gc_b_init;
pub(super) use crate::leaf::cache::gc_b_key as sift_r3_gc_b_key;
pub(super) use crate::leaf::cache::gc_b_read_cached_try as sift_r3_gc_b_read_cached_try;
pub(super) use crate::leaf::cache::gc_b_read_unkept_try as sift_r3_gc_b_read_unkept_try;
pub(super) use crate::leaf::cache::gc_f_copy_keep_try as sift_r3_gc_f_copy_keep_try;
pub(super) use crate::leaf::cache::gc_f_drop_unkept;
pub(super) use crate::leaf::cache::gc_f_free_bufs;
pub(super) use crate::leaf::cache::gc_f_inflate_try as sift_r3_gc_f_inflate_try;
pub(super) use crate::leaf::cache::gc_f_init as sift_r3_gc_f_init;
pub(super) use crate::leaf::cache::gc_f_install_unkept_try as sift_r3_gc_f_install_unkept_try;
pub(super) use crate::leaf::cache::gc_f_key as sift_r3_gc_f_key;
pub(super) use crate::leaf::cache::gc_g_adopt_and_attach_try;
pub(super) use crate::leaf::cache::gc_g_bytes;
pub(super) use crate::leaf::cache::gc_g_drop_entry;
pub(super) use crate::leaf::cache::gc_g_init;
pub(super) use crate::leaf::cache::gc_g_key;
pub(super) use crate::leaf::cache::gc_g_load_lazy_try;
pub(super) use crate::leaf::cache::gc_g_oldest_tick;
pub(super) use crate::leaf::cache::gc_g_refcnt as sift_r3_gc_g_refcnt;
pub(super) use crate::leaf::cache::gc_g_release_hold;
pub(super) use crate::leaf::cache::gc_g_set_idle_cb;
pub(super) use crate::leaf::cache::gc_g_track_uncached_try;
pub(super) use crate::leaf::cache::gc_g_victim;
pub(super) use crate::leaf::cache::gc_locate_checked_try as sift_r3_gc_locate_checked_try;

#[inline]
pub(super) fn drop_g_slot(slot: Option<HostGSlot>) {
    if let Some(s) = slot {
        // SAFETY: detaches C LRU hold & unrefs `gb`.
        unsafe { gc_g_drop_entry(s.c_entry, s.gb) };
    }
}

#[inline]
pub(super) fn drop_f_slot(slot: Option<HostFSlot>) {
    if let Some(s) = slot {
        // SAFETY: frees cache-allocated frame arrays.
        unsafe { gc_f_free_bufs(s.off, s.bytes_buf, s.f8) };
    }
}

#[inline]
pub(super) fn drop_b_slot(slot: Option<HostBSlot>) {
    if let Some(s) = slot {
        // SAFETY: frees cache-allocated row-pack block.
        unsafe { sift_cache_free(s.block) };
    }
}

fn retained_granule_bytes(cache_limit: usize) -> usize {
    let scan_budget = cache_limit.min(sift_cache_scan_bytes());
    scan_budget / 2
}

fn g_evict_to(limit: usize, extra: usize, keep: Option<&GranuleCacheKey>) {
    loop {
        if sift_cache_limit_bytes() == 0 {
            break;
        }
        let over = GC.with(|c| c.borrow().g_cached_bytes.saturating_add(extra) > limit);
        if !over {
            break;
        }
        let mut raw_vkey = GKey::default();
        // SAFETY: queries oldest idle granule from C `SiftPinLru`.
        if !unsafe { gc_g_victim(&mut raw_vkey) } {
            break;
        }
        let vkey = to_gkey(raw_vkey);
        if keep == Some(&vkey) {
            break;
        }
        let victim = GC.with(|c| c.borrow_mut().g_remove(&vkey));
        drop_g_slot(victim);
    }
}

/// Callback invoked from `gbuf` when a cached granule becomes idle or active.
///
/// # Safety
/// `key_ptr` must point to a valid `GKey`.
pub unsafe fn sift_rs_gc_granule_idle(key_ptr: &GKey, idle: bool) {
    unsafe { crate::leaf::sift_f2_pg_phase_visit_tbl(1) };
    let key = to_gkey(*key_ptr);
    let hit = GC.with(|c| c.borrow().g_get(&key).map(|s| (s.c_entry, s.gb)));
    let Some((c_entry, gb)) = hit else {
        return;
    };
    // SAFETY: reads current allocated bytes, releases hold if idle, and reads budget limits.
    let (now, lim) = unsafe {
        let now = gc_g_bytes(gb);
        if idle {
            gc_g_release_hold(c_entry);
        }
        let lim = retained_granule_bytes(sift_cache_limit_bytes());
        (now, lim)
    };
    GC.with(|c| {
        let _ = c.borrow_mut().g_update_bytes(&key, now);
    });
    g_evict_to(lim, 0, Some(&key));
    if !idle {
        // SAFETY: commits cache budget.
        let _ = unsafe { sift_cache_commit() };
    }
}

/// Cache callbacks for gcache/fcache/bcache.
pub extern "C" fn sift_rs_gc_g_oldest(_ctx: *mut c_void) -> u64 {
    // SAFETY: reads oldest idle granule tick from C `SiftPinLru`.
    unsafe { gc_g_oldest_tick() }
}

/// Evicts one idle granule.
pub extern "C" fn sift_rs_gc_g_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| {
        let Ok(mut st) = c.try_borrow_mut() else {
            return None;
        };
        let mut raw_vkey = GKey::default();
        // SAFETY: queries oldest idle granule key.
        if !unsafe { gc_g_victim(&mut raw_vkey) } {
            return None;
        }
        st.g_remove(&to_gkey(raw_vkey))
    });
    let had = victim.is_some();
    drop_g_slot(victim);
    had
}

/// Returns oldest frame tick.
pub extern "C" fn sift_rs_gc_f_oldest(_ctx: *mut c_void) -> u64 {
    GC.with(|c| c.try_borrow().map_or(u64::MAX, |st| st.f_oldest_tick()))
}

/// Evicts one frame.
pub extern "C" fn sift_rs_gc_f_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| c.try_borrow_mut().ok().and_then(|mut st| st.f_evict_one()));
    let had = victim.is_some();
    drop_f_slot(victim);
    had
}

/// Evicts all frames.
pub extern "C" fn sift_rs_gc_f_evict_all(_ctx: *mut c_void) {
    let victims = GC.with(|c| c.borrow_mut().f_drain_all());
    for s in victims {
        drop_f_slot(Some(s));
    }
    // SAFETY: drops PG unkept frame context.
    unsafe { gc_f_drop_unkept() };
}

/// Clears unkept frame state when its PG context resets.
pub extern "C" fn sift_rs_gc_f_unkept_gone() {
    GC.with(|c| c.borrow_mut().f_unkept = None);
}

/// Returns oldest row-pack block tick.
pub extern "C" fn sift_rs_gc_b_oldest(_ctx: *mut c_void) -> u64 {
    GC.with(|c| c.try_borrow().map_or(u64::MAX, |st| st.b_oldest_tick()))
}

/// Evicts one row-pack block.
pub extern "C" fn sift_rs_gc_b_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| c.try_borrow_mut().ok().and_then(|mut st| st.b_evict_one()));
    let had = victim.is_some();
    drop_b_slot(victim);
    had
}

/// Evicts all row-pack blocks.
pub extern "C" fn sift_rs_gc_b_evict_all(_ctx: *mut c_void) {
    let victims = GC.with(|c| c.borrow_mut().b_drain_all());
    for s in victims {
        drop_b_slot(Some(s));
    }
    // SAFETY: drops PG unkept block context.
    unsafe { gc_b_drop_unkept() };
}

/// Relcache invalidation across gcache, fcache, and bcache.
pub extern "C" fn sift_rs_gc_invalidate_all(hashvalue: u32) {
    let hits = |relhash: u32| -> bool {
        // SAFETY: pure hash predicate.
        unsafe { sift_f2_inval_hits(relhash, hashvalue) }
    };
    let (gs, fs, bs) = GC.with(|c| {
        let mut st = c.borrow_mut();
        (
            st.g_drain_matching(|_, s| hits(s.relhash)),
            st.f_drain_matching(|_, s| hits(s.relhash)),
            st.b_drain_matching(|_, s| hits(s.relhash)),
        )
    });
    for s in gs {
        drop_g_slot(Some(s));
    }
    for s in fs {
        drop_f_slot(Some(s));
    }
    for s in bs {
        drop_b_slot(Some(s));
    }
}

/// Entrypoint for `sift_f2_gcache_has`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_gcache_has(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut c_void,
    g: u32,
) -> bool {
    let mut uncached = false;
    let mut relhash = 0u32;
    let mut raw_key = GKey::default();
    // SAFETY: extracts key from relation, store, and pin.
    unsafe {
        gc_g_key(
            rel,
            store,
            pin,
            g,
            &mut uncached,
            &mut relhash,
            &mut raw_key,
        )
    };
    if uncached {
        return false;
    }
    let key = to_gkey(raw_key);
    GC.with(|c| {
        let st = c.borrow();
        st.g_inited && st.g_get(&key).is_some_and(|s| s.pin == pin.cast_const())
    })
}

/// Entrypoint for `sift_f2_gcache_get`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_f2_gcache_get(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut c_void,
    g: u32,
    gb_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let need_init = GC.with(|c| !core::mem::replace(&mut c.borrow_mut().g_inited, true));
        let mut uncached = false;
        let mut relhash = 0u32;
        let mut raw_key = GKey::default();
        let (cache_limit, limit) = {
            if need_init {
                gc_g_init();
            }
            let cl = sift_cache_limit_bytes();
            let lim = retained_granule_bytes(cl);
            gc_g_key(
                rel,
                store,
                pin,
                g,
                &mut uncached,
                &mut relhash,
                &mut raw_key,
            );
            (cl, lim)
        };
        let key = to_gkey(raw_key);

        if !uncached {
            let lookup = GC.with(|c| {
                let mut st = c.borrow_mut();
                if let Some(&s) = st.g_get(&key) {
                    if s.pin == pin.cast_const() {
                        return (Some(s.gb), None);
                    }
                    return (None, st.g_remove(&key));
                }
                (None, None)
            });
            drop_g_slot(lookup.1);
            if let Some(cached_gb) = lookup.0 {
                let gb = sift_f2_gbuf_ref(cached_gb);
                g_evict_to(limit, 0, None);
                *gb_out = gb;
                return Ok(());
            }
        }

        g_evict_to(limit, 0, None);
        let (gb, entry_bytes) = gc_g_load_lazy_try(rel, store.cast(), pin, g)?;

        g_evict_to(limit, entry_bytes, None);
        let local_room = cache_limit != 0
            && !uncached
            && GC.with(|c| c.borrow().g_cached_bytes.saturating_add(entry_bytes) <= limit);
        let can_cache = local_room && sift_cache_room(entry_bytes);

        if !can_cache {
            gc_g_track_uncached_try(gb)?;
            *gb_out = gb;
            return Ok(());
        }

        let mut c_entry = ptr::null_mut();
        gc_g_adopt_and_attach_try(&raw_key, gb, &mut c_entry)?;

        let displaced = GC.with(|c| {
            c.borrow_mut().g_insert(
                key,
                HostGSlot {
                    relhash,
                    gb,
                    pin: pin.cast_const(),
                    bytes: entry_bytes,
                    c_entry,
                },
            )
        });
        drop_g_slot(displaced);

        let committed = sift_cache_commit();
        if committed {
            gc_g_set_idle_cb(c_entry, gb);
        } else {
            let removed = GC.with(|c| c.borrow_mut().g_remove(&key));
            drop_g_slot(removed);
            gc_g_track_uncached_try(gb)?;
        }
        *gb_out = gb;
        Ok(())
    }
}
