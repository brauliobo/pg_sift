use crate::common::sift_f2_inval_hits;
pub use crate::host::{sift_cache_commit, sift_cache_free, sift_cache_room};
use crate::host::{sift_cache_limit_bytes, sift_cache_scan_bytes, sift_f2_gbuf_ref};
use crate::leaf::cache::CF2GcEntry;
use crate::types::{CSiftF2GranuleBuf, CSiftF2PartPin, CSiftF2Store};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_STR};
use sift_pg_base::pg::borrow::PgRef;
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
pub use sift_pg_base::abi::sift_types::CSiftStrCell as CStrCell;
#[inline]
pub(super) fn to_loc(loc: RelFileLocator) -> CacheRelLocator {
    CacheRelLocator { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number }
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
    FrameCacheKey { granule: to_gkey(k.granule), col: k.col, frame: k.frame }
}
#[inline]
pub(super) fn to_bkey(k: BKey) -> BlockCacheKey {
    BlockCacheKey { locator: to_loc(k.locator), part_gen: k.part_gen, header_blk: k.header_blk, blk: k.blk }
}
pub(crate) type HostGSlot = GranuleSlot<*mut CSiftF2GranuleBuf, *const CSiftF2PartPin, *mut CF2GcEntry>;
pub(crate) type HostFSlot = FrameSlot<*mut u32, *mut c_char, *mut f64>;
pub(super) type HostBSlot = BlockSlot<*mut c_void>;
pub(super) type HostGCache = GCacheCore<
    *mut CSiftF2GranuleBuf,
    *const CSiftF2PartPin,
    *mut CF2GcEntry,
    *mut u32,
    *mut c_char,
    *mut f64,
    *mut c_void,
>;
#[derive(Debug)]
pub struct SiftF2FrameRs {
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) state: FrameState,
}
#[derive(Debug)]
pub(super) enum FrameState {
    Empty,
    Seen(FrameCacheKey),
    Kept(HostFSlot),
}
sift_pg_base::pg_backend_local! {
    pub(super) static GC: RefCell<HostGCache> = RefCell::new(HostGCache::new());
}
pub(super) fn ensure_cache(
    kind: CacheKind,
    initialized: impl Fn(&mut HostGCache) -> &mut bool,
) -> Result<(), sift_host::SiftError> {
    if !GC.with(|c| *initialized(&mut c.borrow_mut())) {
        kind.init()?;
        GC.with(|c| *initialized(&mut c.borrow_mut()) = true);
    }
    Ok(())
}
pub(super) use crate::leaf::cache::gc_b_drop_unkept;
pub(super) use crate::leaf::cache::gc_b_key as sift_r3_gc_b_key;
pub(super) use crate::leaf::cache::gc_f_copy_keep_try as sift_r3_gc_f_copy_keep_try;
pub(super) use crate::leaf::cache::gc_f_inflate_try as sift_r3_gc_f_inflate_try;
pub(super) use crate::leaf::cache::gc_f_install_unkept_try as sift_r3_gc_f_install_unkept_try;
pub(super) use crate::leaf::cache::gc_f_key as sift_r3_gc_f_key;
pub(super) use crate::leaf::cache::{
    CacheKind, gc_g_adopt_and_attach_try, gc_g_bytes, gc_g_drop_entry, gc_g_key, gc_g_load_lazy_try, gc_g_oldest_tick,
};
pub(super) use crate::leaf::cache::{gc_f_drop_unkept, gc_f_free_bufs};
pub(super) use crate::leaf::cache::{gc_g_release_hold, gc_g_set_idle_cb, gc_g_track_uncached, gc_g_victim};
#[inline]
pub(super) fn drop_g_slot(slot: Option<HostGSlot>) {
    if let Some(s) = slot {
        gc_g_drop_entry(s);
    }
}
#[inline]
pub(super) fn drop_f_slot(slot: Option<HostFSlot>) {
    if let Some(s) = slot {
        gc_f_free_bufs(s);
    }
}
#[inline]
pub(super) fn drop_b_slot(slot: Option<HostBSlot>) {
    if let Some(s) = slot {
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
        let Some(raw_vkey) = gc_g_victim() else { break };
        let vkey = to_gkey(raw_vkey);
        if keep == Some(&vkey) {
            break;
        }
        let victim = GC.with(|c| c.borrow_mut().g_remove(&vkey));
        drop_g_slot(victim);
    }
}
pub fn sift_rs_gc_granule_idle(key_ptr: &GKey, idle: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::sift_f2_pg_phase_visit_tbl(1)?;
        let key = to_gkey(*key_ptr);
        let hit = GC.with(|c| c.borrow().g_get(&key).map(|s| (s.c_entry, s.gb)));
        let Some((c_entry, gb)) = hit else {
            return Ok(());
        };
        let (now, lim) = {
            let now = gc_g_bytes(&*gb);
            if idle {
                gc_g_release_hold(&mut *c_entry);
            }
            let lim = retained_granule_bytes(sift_cache_limit_bytes());
            (now, lim)
        };
        GC.with(|c| {
            let _ = c.borrow_mut().g_update_bytes(&key, now);
        });
        g_evict_to(lim, 0, Some(&key));
        if !idle {
            let _ = sift_cache_commit();
        }
        Ok(())
    }
}
pub extern "C" fn sift_rs_gc_g_oldest(_ctx: *mut c_void) -> u64 {
    gc_g_oldest_tick()
}
pub extern "C" fn sift_rs_gc_g_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| {
        let Ok(mut st) = c.try_borrow_mut() else {
            return None;
        };
        st.g_remove(&to_gkey(gc_g_victim()?))
    });
    let had = victim.is_some();
    drop_g_slot(victim);
    had
}
pub extern "C" fn sift_rs_gc_f_oldest(_ctx: *mut c_void) -> u64 {
    GC.with(|c| c.try_borrow().map_or(u64::MAX, |st| st.f_oldest_tick()))
}
pub extern "C" fn sift_rs_gc_f_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| c.try_borrow_mut().ok().and_then(|mut st| st.f_evict_one()));
    let had = victim.is_some();
    drop_f_slot(victim);
    had
}
pub extern "C" fn sift_rs_gc_f_evict_all(_ctx: *mut c_void) {
    let victims = GC.with(|c| c.borrow_mut().f_drain_all());
    for s in victims {
        drop_f_slot(Some(s));
    }
    gc_f_drop_unkept();
}
pub fn sift_rs_gc_f_unkept_gone() {
    GC.with(|c| c.borrow_mut().f_unkept = None);
}
pub extern "C" fn sift_rs_gc_b_oldest(_ctx: *mut c_void) -> u64 {
    GC.with(|c| c.try_borrow().map_or(u64::MAX, |st| st.b_oldest_tick()))
}
pub extern "C" fn sift_rs_gc_b_evict_one(_ctx: *mut c_void) -> bool {
    let victim = GC.with(|c| c.try_borrow_mut().ok().and_then(|mut st| st.b_evict_one()));
    let had = victim.is_some();
    drop_b_slot(victim);
    had
}
pub extern "C" fn sift_rs_gc_b_evict_all(_ctx: *mut c_void) {
    let victims = GC.with(|c| c.borrow_mut().b_drain_all());
    for s in victims {
        drop_b_slot(Some(s));
    }
    gc_b_drop_unkept();
}
pub(super) fn drain_gcache(
    g_pred: impl Fn(&GranuleCacheKey, &HostGSlot) -> bool,
    f_pred: impl Fn(&FrameCacheKey, &HostFSlot) -> bool,
    b_pred: impl Fn(&BlockCacheKey, &HostBSlot) -> bool,
) {
    let (gs, fs, bs) = GC.with(|c| {
        let mut st = c.borrow_mut();
        (st.g_drain_matching(g_pred), st.f_drain_matching(f_pred), st.b_drain_matching(b_pred))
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
pub extern "C" fn sift_rs_gc_invalidate_all(hashvalue: u32) {
    let hits = |relhash: u32| -> bool { unsafe { sift_f2_inval_hits(relhash, hashvalue) } };
    drain_gcache(|_, s| hits(s.relhash), |_, s| hits(s.relhash), |_, s| hits(s.relhash));
}
pub fn sift_rs_f2_gcache_has(rel: &HostRel, store: &CSiftF2Store, pin: &CSiftF2PartPin, g: u32) -> bool {
    if pin.uncached.get() {
        return false;
    }
    let key = to_gkey(gc_g_key(rel, pin, g, store.schema_hash).0);
    GC.with(|c| {
        let st = c.borrow();
        st.g_inited && st.g_get(&key).is_some_and(|s| ptr::eq(s.pin, pin))
    })
}
pub fn sift_rs_f2_gcache_get<'a>(
    rel: &HostRel,
    store: &CSiftF2Store,
    pin: &'a CSiftF2PartPin,
    g: u32,
) -> Result<PgRef<'a, CSiftF2GranuleBuf>, sift_host::SiftError> {
    unsafe {
        ensure_cache(CacheKind::Granules, |cache| &mut cache.g_inited)?;
        let cache_limit = sift_cache_limit_bytes();
        let limit = retained_granule_bytes(cache_limit);
        let (raw_key, relhash) = gc_g_key(rel, pin, g, store.schema_hash);
        let uncached = pin.uncached.get();
        let key = to_gkey(raw_key);
        if !uncached {
            let lookup = GC.with(|c| {
                let mut st = c.borrow_mut();
                if let Some(&s) = st.g_get(&key) {
                    if ptr::eq(s.pin, pin) {
                        return (Some(s.gb), None);
                    }
                    return (None, st.g_remove(&key));
                }
                (None, None)
            });
            drop_g_slot(lookup.1);
            if let Some(cached_gb) = lookup.0 {
                sift_f2_gbuf_ref(&*cached_gb.cast());
                g_evict_to(limit, 0, None);
                return PgRef::from_raw(cached_gb.cast())
                    .ok_or_else(|| sift_host::SiftError::invariant("missing cached granule"));
            }
        }
        g_evict_to(limit, 0, None);
        let gb = gc_g_load_lazy_try(rel, store, pin, g)?;
        let entry_bytes = gc_g_bytes(&*gb.as_ptr());
        g_evict_to(limit, entry_bytes, None);
        let local_room = cache_limit != 0
            && !uncached
            && GC.with(|c| c.borrow().g_cached_bytes.saturating_add(entry_bytes) <= limit);
        let can_cache = local_room && sift_cache_room(entry_bytes);
        if !can_cache {
            gc_g_track_uncached(gb)?;
            return Ok(gb);
        }
        let c_entry = gc_g_adopt_and_attach_try(raw_key, gb)?;
        let displaced = GC.with(|c| {
            c.borrow_mut().g_insert(
                key,
                HostGSlot { relhash, gb: gb.as_ptr(), pin, bytes: entry_bytes, c_entry: c_entry.as_ptr() },
            )
        });
        drop_g_slot(displaced);
        let committed = sift_cache_commit();
        if committed {
            gc_g_set_idle_cb(c_entry, &mut *gb.as_ptr());
        } else {
            let removed = GC.with(|c| c.borrow_mut().g_remove(&key));
            drop_g_slot(removed);
            gc_g_track_uncached(gb)?;
        }
        Ok(gb)
    }
}
