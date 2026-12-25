//! Live C-ABI cutover for `src/table/f2/gcache.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_table_am::gcache`.

use crate::r3_core_ffi::cachebudget_evict::{sift_cache_limit_bytes, sift_cache_scan_bytes};
pub(crate) use crate::r3_core_ffi::crt::cache_prog::{
    sift_cache_commit, sift_cache_free, sift_cache_room,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_ref;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub(super) use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_STR};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;
use sift_table_am::chain_cache::CacheRelLocator;
use sift_table_am::gcache::{
    BlockCacheKey, BlockSlot, FrameCacheKey, FrameSlot, GCacheCore, GranuleCacheKey, GranuleSlot,
};

use crate::ffi_guard;
use crate::guard::host_try;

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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStrCell {
    pub p: *const c_char,
    pub len: u32,
}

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
    pub cx: *mut c_void,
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

pub(super) use crate::r3_tbl2_ffi::pg_leaf::cache::{
    gc_b_drop_unkept as sift_r3_gc_b_drop_unkept, gc_b_init as sift_r3_gc_b_init,
    gc_b_key as sift_r3_gc_b_key, gc_b_read_cached_try as sift_r3_gc_b_read_cached_try,
    gc_b_read_unkept_try as sift_r3_gc_b_read_unkept_try,
    gc_f_copy_keep_try as sift_r3_gc_f_copy_keep_try, gc_f_drop_unkept as sift_r3_gc_f_drop_unkept,
    gc_f_free_bufs as sift_r3_gc_f_free_bufs, gc_f_inflate_try as sift_r3_gc_f_inflate_try,
    gc_f_init as sift_r3_gc_f_init, gc_f_install_unkept_try as sift_r3_gc_f_install_unkept_try,
    gc_f_key as sift_r3_gc_f_key, gc_g_adopt_and_attach_try as sift_r3_gc_g_adopt_and_attach_try,
    gc_g_bytes as sift_r3_gc_g_bytes, gc_g_drop_entry as sift_r3_gc_g_drop_entry,
    gc_g_init as sift_r3_gc_g_init, gc_g_key as sift_r3_gc_g_key,
    gc_g_load_lazy_try as sift_r3_gc_g_load_lazy_try, gc_g_oldest_tick as sift_r3_gc_g_oldest_tick,
    gc_g_refcnt as sift_r3_gc_g_refcnt, gc_g_release_hold as sift_r3_gc_g_release_hold,
    gc_g_set_idle_cb as sift_r3_gc_g_set_idle_cb,
    gc_g_track_uncached_try as sift_r3_gc_g_track_uncached_try, gc_g_victim as sift_r3_gc_g_victim,
    gc_locate_checked_try as sift_r3_gc_locate_checked_try,
};

unsafe extern "C" {
    fn sift_f2_inval_hits(relhash: u32, hv: u32) -> bool;
}

#[inline]
pub(super) fn drop_g_slot(slot: Option<HostGSlot>) {
    if let Some(s) = slot {
        // SAFETY: detaches C LRU hold & unrefs `gb`.
        unsafe { sift_r3_gc_g_drop_entry(s.c_entry, s.gb) };
    }
}

#[inline]
pub(super) fn drop_f_slot(slot: Option<HostFSlot>) {
    if let Some(s) = slot {
        // SAFETY: frees cache-allocated frame arrays.
        unsafe { sift_r3_gc_f_free_bufs(s.off, s.bytes_buf, s.f8) };
    }
}

#[inline]
pub(super) fn drop_b_slot(slot: Option<HostBSlot>) {
    if let Some(s) = slot {
        // SAFETY: frees cache-allocated row-pack block.
        unsafe { sift_cache_free(s.block) };
    }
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
        if !unsafe { sift_r3_gc_g_victim(&mut raw_vkey) } {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gc_granule_idle(key_ptr: *const GKey, idle: bool) {
    // SAFETY: `key_ptr` is owned by `c_entry`.
    let key = to_gkey(unsafe { *key_ptr });
    let hit = GC.with(|c| c.borrow().g_get(&key).map(|s| (s.c_entry, s.gb)));
    let Some((c_entry, gb)) = hit else {
        return;
    };
    // SAFETY: reads current allocated bytes, releases hold if idle, and reads budget limits.
    let (now, lim) = unsafe {
        let now = sift_r3_gc_g_bytes(gb);
        if idle {
            sift_r3_gc_g_release_hold(c_entry);
        }
        let lim = (sift_cache_limit_bytes() / 2).min(sift_cache_scan_bytes());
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_g_oldest(_ctx: *mut c_void) -> u64 {
    // SAFETY: reads oldest idle granule tick from C `SiftPinLru`.
    unsafe { sift_r3_gc_g_oldest_tick() }
}

/// Evicts one idle granule.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_g_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| {
        let Ok(mut st) = c.try_borrow_mut() else {
            return None;
        };
        let mut raw_vkey = GKey::default();
        // SAFETY: queries oldest idle granule key.
        if !unsafe { sift_r3_gc_g_victim(&mut raw_vkey) } {
            return None;
        }
        st.g_remove(&to_gkey(raw_vkey))
    });
    let had = victim.is_some();
    drop_g_slot(victim);
    had
}

/// Returns oldest frame tick.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_f_oldest(_ctx: *mut c_void) -> u64 {
    GC.with(|c| c.try_borrow().map_or(u64::MAX, |st| st.f_oldest_tick()))
}

/// Evicts one frame.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_f_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| c.try_borrow_mut().ok().and_then(|mut st| st.f_evict_one()));
    let had = victim.is_some();
    drop_f_slot(victim);
    had
}

/// Evicts all frames.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_f_evict_all(_ctx: *mut c_void) {
    let victims = GC.with(|c| c.borrow_mut().f_drain_all());
    for s in victims {
        drop_f_slot(Some(s));
    }
    // SAFETY: drops PG unkept frame context.
    unsafe { sift_r3_gc_f_drop_unkept() };
}

/// Clears unkept frame state when its PG context resets.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_f_unkept_gone() {
    GC.with(|c| c.borrow_mut().f_unkept = None);
}

/// Returns oldest row-pack block tick.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_b_oldest(_ctx: *mut c_void) -> u64 {
    GC.with(|c| c.try_borrow().map_or(u64::MAX, |st| st.b_oldest_tick()))
}

/// Evicts one row-pack block.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_b_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| c.try_borrow_mut().ok().and_then(|mut st| st.b_evict_one()));
    let had = victim.is_some();
    drop_b_slot(victim);
    had
}

/// Evicts all row-pack blocks.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_gc_b_evict_all(_ctx: *mut c_void) {
    let victims = GC.with(|c| c.borrow_mut().b_drain_all());
    for s in victims {
        drop_b_slot(Some(s));
    }
    // SAFETY: drops PG unkept block context.
    unsafe { sift_r3_gc_b_drop_unkept() };
}

/// Relcache invalidation across gcache, fcache, and bcache.
#[unsafe(no_mangle)]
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
pub(crate) unsafe fn sift_rs_f2_gcache_has(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
) -> bool {
    let mut uncached = false;
    let mut relhash = 0u32;
    let mut raw_key = GKey::default();
    // SAFETY: extracts key from relation, store, and pin.
    unsafe {
        sift_r3_gc_g_key(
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
pub(crate) unsafe fn sift_rs_f2_gcache_get(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
    gb_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let need_init = GC.with(|c| !core::mem::replace(&mut c.borrow_mut().g_inited, true));
        let mut uncached = false;
        let mut relhash = 0u32;
        let mut raw_key = GKey::default();
        // SAFETY: initializes host hooks once, reads budget limits, and builds granule key.
        let (cache_limit, limit) = unsafe {
            if need_init {
                sift_r3_gc_g_init();
            }
            let cl = sift_cache_limit_bytes();
            let lim = (cl / 2).min(sift_cache_scan_bytes());
            sift_r3_gc_g_key(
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
                // SAFETY: increments refcount on cached granule.
                let gb = unsafe { sift_f2_gbuf_ref(cached_gb) };
                g_evict_to(limit, 0, None);
                // SAFETY: caller provides writable `gb_out`.
                unsafe { *gb_out = gb };
                return Ok(());
            }
        }

        let mut gb: *mut c_void = ptr::null_mut();
        let mut entry_bytes: usize = 0;
        host_try(|eb| {
            // SAFETY: loads lazy granule inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_gc_g_load_lazy_try(rel, store, pin, g, &mut gb, &mut entry_bytes, eb) }
        })?;

        g_evict_to(limit, entry_bytes, None);
        let local_room = cache_limit != 0
            && !uncached
            && GC.with(|c| c.borrow().g_cached_bytes.saturating_add(entry_bytes) <= limit);
        // SAFETY: checks global cache room with `GC` unborrowed so eviction callbacks can run.
        let can_cache = local_room && unsafe { sift_cache_room(entry_bytes) };

        if !can_cache {
            host_try(|eb| {
                // SAFETY: adopts into `TopTransactionContext` and tracks xact inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_gc_g_track_uncached_try(gb, eb) }
            })?;
            // SAFETY: caller provides writable `gb_out`.
            unsafe { *gb_out = gb };
            return Ok(());
        }

        let mut c_entry: *mut c_void = ptr::null_mut();
        host_try(|eb| {
            // SAFETY: adopts into `gcache_cx`, allocates C hold entry, and attaches to `gb`.
            unsafe { sift_r3_gc_g_adopt_and_attach_try(&raw_key, gb, &mut c_entry, eb) }
        })?;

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

        // SAFETY: commits cache budget.
        let committed = unsafe { sift_cache_commit() };
        if committed {
            // SAFETY: enables `on_idle` callback on `gb`.
            unsafe { sift_r3_gc_g_set_idle_cb(c_entry, gb) };
        } else {
            let removed = GC.with(|c| c.borrow_mut().g_remove(&key));
            drop_g_slot(removed);
            host_try(|eb| {
                // SAFETY: falls back to transaction-tracked uncached granule.
                unsafe { sift_r3_gc_g_track_uncached_try(gb, eb) }
            })?;
        }
        // SAFETY: caller provides writable `gb_out`.
        unsafe { *gb_out = gb };
        Ok(())
    })
}
