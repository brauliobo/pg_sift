pub(super) use crate::crt::host::cache_prog::{
    sift_cache_adopt_in, sift_cache_commit, sift_cache_resync_context, sift_cache_retire_context, sift_cache_room,
};
use core::ffi::c_void;
#[cfg(feature = "testing")]
use core::mem;
use core::ptr::NonNull;
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::HostMemCtx;
pub use sift_col_am::dictcache::{AskEnt, DictCacheState, DictKey, RelLoc};
use sift_pg_base::pg::{McxtOps, McxtRef};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
#[derive(Clone, Copy)]
pub(super) struct CachedObj(NonNull<c_void>);
impl CachedObj {
    #[inline]
    pub(super) fn from_raw(ptr: *mut c_void) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }
    #[inline]
    pub(super) fn as_ptr(self) -> *mut c_void {
        self.0.as_ptr()
    }
    #[inline]
    fn addr(self) -> usize {
        self.0.as_ptr() as usize
    }
}
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Debug)]
pub struct SiftCDictCacheStats {
    pub loads: AtomicU64,
    pub hits: AtomicU64,
    pub head_loads: AtomicU64,
    pub head_hits: AtomicU64,
    pub zone_loads: AtomicU64,
    pub zone_hits: AtomicU64,
}
#[cfg(feature = "testing")]
const _: () = assert!(mem::size_of::<SiftCDictCacheStats>() == 48);
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Debug)]
pub struct SiftStreamDictStats {
    pub parsed: AtomicU64,
    pub live: AtomicU64,
    pub peak: AtomicU64,
}
#[cfg(feature = "testing")]
const _: () = assert!(mem::size_of::<SiftStreamDictStats>() == 24);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_cdict_cache_stats: SiftCDictCacheStats = SiftCDictCacheStats {
    loads: AtomicU64::new(0),
    hits: AtomicU64::new(0),
    head_loads: AtomicU64::new(0),
    head_hits: AtomicU64::new(0),
    zone_loads: AtomicU64::new(0),
    zone_hits: AtomicU64::new(0),
};
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_stream_dict_stats: SiftStreamDictStats =
    SiftStreamDictStats { parsed: AtomicU64::new(0), live: AtomicU64::new(0), peak: AtomicU64::new(0) };
static STATE: OnceLock<Mutex<DictCacheState>> = OnceLock::new();
pub(super) static RELATIONS_CHANGED: AtomicBool = AtomicBool::new(false);
pub(super) fn cache() -> MutexGuard<'static, DictCacheState> {
    STATE.get_or_init(|| Mutex::new(DictCacheState::new())).lock().unwrap_or_else(PoisonError::into_inner)
}
pub(super) use crate::col::types::{
    sift_flip7_dc_alloc_bisect, sift_flip7_dc_alloc_bisect_slots, sift_flip7_dc_alloc_lens,
    sift_flip7_dc_backend_cache_kb, sift_flip7_dc_dict_meta, sift_flip7_dc_dict_set_built, sift_flip7_dc_entry_key,
    sift_flip7_dc_head_matches, sift_flip7_dc_mem_allocated, sift_flip7_dc_note_hit, sift_flip7_dc_pin_register,
    sift_flip7_dc_register, sift_flip7_dc_rel_exists, sift_flip7_dc_seg_key, sift_flip7_dc_snap_gen,
};
pub(super) use crate::crt::cachebudget_evict::sift_cache_cx_bytes;
pub(super) use crate::crt::cachebudget_evict::{sift_cache_budget_explicit, sift_cache_limit_bytes, sift_cache_tick};
pub(super) use crate::crt::cachebudget_ops::sift_cache_delete_context;
unsafe extern "C" fn on_relcache_changed() {
    RELATIONS_CHANGED.store(true, Ordering::Release);
}
/// Deletes the context of an entry that left the cache. 0 is none.
pub(super) fn delete_context(cx: usize) {
    if cx != 0 {
        // SAFETY: the cache owned the context, and gave it up with the entry.
        unsafe { sift_cache_delete_context(cx as *mut HostMemCtx) };
    }
}
fn is_too_large(size: usize) -> bool {
    size > sift_cache_limit_bytes() / 2
}
pub(super) fn has_room(size: usize) -> bool {
    !is_too_large(size) && unsafe { sift_cache_room(size) }
}
/// Counts what a cached entry grew by, and gives it up when the budget has no room for that.
pub(super) fn settle_growth(id: u64, bytes: usize) {
    let Some((cx, size)) = cache().grow(id, bytes) else { return };
    unsafe { sift_cache_resync_context(cx as *mut HostMemCtx) };
    if !is_too_large(size) && unsafe { sift_cache_commit() } {
        return;
    }
    let (cx, is_unused) = cache().detach_by_id(id, true);
    if is_unused {
        delete_context(cx);
    } else if cx != 0 {
        unsafe { sift_cache_retire_context(cx as *mut HostMemCtx) };
    }
}
fn unpin_entry(ent_id: u64) {
    let cx = cache().unpin(ent_id, || sift_cache_tick());
    delete_context(cx);
}
unsafe extern "C" fn on_unpin(ent_id: u64) {
    unpin_entry(ent_id);
}
unsafe extern "C" fn dict_oldest_cb(_ctx: *mut c_void) -> u64 {
    cache().oldest_tick()
}
unsafe extern "C" fn dict_evict_one_cb(_ctx: *mut c_void) -> bool {
    let cx = cache().evict_one();
    delete_context(cx);
    cx != 0
}
unsafe extern "C" fn dict_evict_all_cb(_ctx: *mut c_void) {
    let evicted = cache().evict_all();
    evicted.into_iter().for_each(delete_context);
}
unsafe extern "C" fn dict_bytes_cb(_ctx: *mut c_void) -> usize {
    let cx = cache().cache_cx;
    if cx == 0 { 0 } else { unsafe { sift_cache_cx_bytes(cx as *mut HostMemCtx) } }
}
pub(super) unsafe extern "C" fn dict_cached_built_cb(_d: *mut c_void, arg: *mut c_void) {
    let id = arg.addr() as u64;
    let Some((cx, size)) = cache().by_id.get(&id).filter(|e| !e.stale && e.cx != 0).map(|e| (e.cx, e.size)) else {
        return;
    };
    let now = unsafe { sift_flip7_dc_mem_allocated(McxtRef::from_raw(cx as *mut HostMemCtx)) };
    settle_growth(id, now.saturating_sub(size));
}
pub(super) fn ensure_init() -> *mut HostMemCtx {
    let kept = cache().cache_cx;
    if kept != 0 {
        return kept as *mut HostMemCtx;
    }
    let cx = unsafe {
        sift_flip7_dc_register(dict_oldest_cb, dict_evict_one_cb, dict_evict_all_cb, dict_bytes_cb, on_relcache_changed)
    };
    cache().cache_cx = cx as usize;
    cx
}
fn finish_find_pin(
    id: u64,
    obj: usize,
    reg: Result<(), sift_host::SiftError>,
    unpin: impl FnOnce(u64),
) -> Option<CachedObj> {
    if reg.is_err() {
        unpin(id);
        return None;
    }
    CachedObj::from_raw(obj as *mut c_void)
}
fn finish_insert_pin(id: u64, reg: Result<(), sift_host::SiftError>, rollback: impl FnOnce(u64)) -> Option<u64> {
    if reg.is_err() {
        rollback(id);
        return None;
    }
    Some(id)
}
pub(super) fn find_and_pin(key: &DictKey, mcxt: Option<McxtRef<'_>>) -> Option<CachedObj> {
    let found = cache().pin_lookup(key, || sift_cache_tick());
    unsafe { sift_flip7_dc_note_hit(found.is_some()) };
    let (id, obj) = found?;
    let mcxt_ptr = mcxt.map_or(core::ptr::null_mut(), |m| m.as_ptr());
    let reg = unsafe { sift_flip7_dc_pin_register(McxtRef::from_raw(mcxt_ptr), id, on_unpin) };
    finish_find_pin(id, obj, reg, unpin_entry)
}
#[test]
fn pin_register_error_releases_pin_and_rolls_back_insert() {
    let mut unpinned = 0u64;
    let obj = finish_find_pin(7, 0x1000, Err(sift_host::SiftError::oom("oom", "")), |id| unpinned = id);
    assert!(obj.is_none());
    assert_eq!(unpinned, 7);

    let mut rolled_back = 0u64;
    let inserted = finish_insert_pin(9, Err(sift_host::SiftError::oom("oom", "")), |id| rolled_back = id);
    assert!(inserted.is_none());
    assert_eq!(rolled_back, 9);
}
/// Drops the entry of `key`. False when it is in use.
pub(super) fn vacate_key(key: &DictKey) -> bool {
    let cx = {
        let mut st = cache();
        let Some(&id) = st.entries.get(key) else { return true };
        if st.by_id.get(&id).is_some_and(|e| e.pins > 0) {
            return false;
        }
        st.unlink_and_drop_id(id)
    };
    delete_context(cx);
    true
}
/// Keeps `obj` with its context, pinned in `mcxt` unless that is none. None when the budget has no room for it;
/// the context then belongs to `mcxt`, or to the current one.
pub(super) fn insert_entry(
    key: DictKey,
    cx: McxtRef<'_>,
    obj: CachedObj,
    size: usize,
    mcxt: Option<McxtRef<'_>>,
) -> Option<u64> {
    let cache_cx = ensure_init();
    if cache_cx.is_null() {
        return None;
    }
    let cx_ptr = cx.as_ptr();
    let tick = sift_cache_tick();
    let id = cache().insert_pinned(key, cx_ptr as usize, obj.addr(), size, tick);
    unsafe {
        sift_cache_adopt_in(cx_ptr, cache_cx);
        if !sift_cache_commit() {
            cache().unlink_and_drop_id(id);
            sift_cache_adopt_in(cx_ptr, mcxt.map_or_else(|| sift_flip7_dc_cur_mcxt(), |m| m.as_ptr()));
            return None;
        }
        if let Some(m) = mcxt {
            let reg = sift_flip7_dc_pin_register(m, id, on_unpin);
            return finish_insert_pin(id, reg, |ent| {
                cache().unlink_and_drop_id(ent);
                sift_cache_adopt_in(cx_ptr, m.as_ptr());
            });
        }
    }
    let mut st = cache();
    if let Some(e) = st.by_id.get_mut(&id) {
        e.pins = 0;
        let order = (e.used, e.seq);
        st.eligible.insert(order, id);
    }
    Some(id)
}
pub(super) fn drop_rel_unpinned(loc: RelLoc, keep: Option<&HashSet<u64>>) {
    let dropped = cache().drop_rel_unpinned(loc, keep);
    dropped.into_iter().for_each(delete_context);
}
pub(super) use crate::col::pg_prim::sift_cpg_mcxt_current as sift_flip7_dc_cur_mcxt;
