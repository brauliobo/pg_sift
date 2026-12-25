//! Core per-backend LRU/budget state for segment dictionary/metadata cache (`src/col/dictcache.c`).
//! C-ABI entrypoints live in `col_dictcache_api.rs`.

use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use sift_abi::{HostMemCtx, SiftErrBuf};
pub use sift_col_am::dictcache::{AskEnt, DictCacheState, DictKey, RelLoc};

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
const _: () = assert!(core::mem::size_of::<SiftCDictCacheStats>() == 48);

#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Debug)]
pub struct SiftStreamDictStats {
    pub parsed: AtomicU64,
    pub live: AtomicU64,
    pub peak: AtomicU64,
}

#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<SiftStreamDictStats>() == 24);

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
pub static sift_stream_dict_stats: SiftStreamDictStats = SiftStreamDictStats {
    parsed: AtomicU64::new(0),
    live: AtomicU64::new(0),
    peak: AtomicU64::new(0),
};

static STATE: OnceLock<Mutex<DictCacheState>> = OnceLock::new();
pub(super) static RELATIONS_CHANGED: AtomicBool = AtomicBool::new(false);

pub(super) fn state() -> &'static Mutex<DictCacheState> {
    STATE.get_or_init(|| Mutex::new(DictCacheState::new()))
}

pub(super) unsafe fn sift_cache_limit_bytes() -> usize {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes()
}

pub(super) unsafe fn sift_cache_budget_explicit() -> bool {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_budget_explicit()
}

pub(super) unsafe fn sift_cache_tick() -> u64 {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_tick()
}

#[inline]
pub(super) unsafe fn sift_cache_cx_bytes(cx: *mut HostMemCtx) -> usize {
    unsafe { crate::r3_core_ffi::cachebudget_evict::sift_cache_cx_bytes(cx.cast()) }
}

#[inline]
pub(super) unsafe fn sift_cache_delete_context(cx: *mut HostMemCtx) {
    unsafe { crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(cx.cast()) }
}

unsafe extern "C" {
    pub(super) fn sift_flip7_dc_register(
        oldest: unsafe extern "C" fn(*mut c_void) -> u64,
        evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
        evict_all: unsafe extern "C" fn(*mut c_void),
        bytes: unsafe extern "C" fn(*mut c_void) -> usize,
        relcache_cb: unsafe extern "C" fn(),
    ) -> *mut HostMemCtx;
    pub(super) fn sift_flip7_dc_backend_cache_kb() -> c_int;
    pub(super) fn sift_cache_room(need: usize) -> bool;
    pub(super) fn sift_cache_commit() -> bool;
    pub(super) fn sift_flip7_dc_mem_allocated(cx: *mut HostMemCtx) -> usize;
    pub(super) fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx);
    pub(super) fn sift_cache_resync_context(cx: *mut c_void);
    pub(super) fn sift_cache_retire_context(cx: *mut c_void);
    pub(super) fn sift_flip7_dc_note_hit(hit: bool);
    pub(super) fn sift_flip7_dc_pin_register(
        mcxt: *mut HostMemCtx,
        ent_id: u64,
        unpin_cb: unsafe extern "C" fn(u64),
    );
    pub(super) fn sift_flip7_dc_rel_exists(spc_oid: u32, rel_number: u32) -> bool;
    pub(super) fn sift_flip7_dc_index_loc(
        index: *const c_void,
        spc: *mut u32,
        db: *mut u32,
        rel: *mut u32,
    );
    pub(super) fn sift_flip7_dc_entry_key(
        index: *const c_void,
        entry: *const c_void,
        col: c_int,
        unit: u32,
        out: *mut DictKey,
    );
    pub(super) fn sift_flip7_dc_seg_key(
        seg: *const c_void,
        col: c_int,
        unit: u32,
        out: *mut DictKey,
        seg_mcxt_out: *mut *mut HostMemCtx,
    );
    pub(super) fn sift_flip7_dc_head_matches(hd: *const c_void, h: *const c_void) -> bool;
    pub(super) fn sift_flip7_dc_snap_info(
        snap: *const c_void,
        version_out: *mut u32,
        nsegs_out: *mut c_int,
    );
    pub(super) fn sift_flip7_dc_snap_gen(snap: *const c_void, idx: c_int) -> u64;
    pub(super) fn sift_flip7_dc_dict_meta(
        d: *mut c_void,
        n_out: *mut u32,
        needs_built_cb: *mut bool,
    );
    pub(super) fn sift_flip7_dc_dict_set_built(
        d: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
        arg: *mut c_void,
    );
    pub(super) fn sift_flip7_dc_alloc_bisect(
        seg_mcxt: *mut HostMemCtx,
        cx_out: *mut *mut HostMemCtx,
    ) -> *mut c_void;
    pub(super) fn sift_flip7_dc_alloc_bisect_slots(
        seg_mcxt: *mut HostMemCtx,
        slots: u32,
        cx_out: *mut *mut HostMemCtx,
    ) -> *mut c_void;
    pub(super) fn sift_flip7_dc_alloc_lens(
        n: u32,
        counts: *const u32,
        nelems: u32,
        cx_out: *mut *mut HostMemCtx,
        size_out: *mut usize,
    ) -> *mut c_void;
}
use crate::r3_f2_fm_ffi::fm_leaf::sift_r3_cache_create_context_in_try;

unsafe extern "C" fn on_relcache_changed() {
    RELATIONS_CHANGED.store(true, Ordering::Release);
}

pub(super) unsafe extern "C" fn on_unpin(ent_id: u64) {
    let delete_cx = state().lock().map_or(0, |mut st| {
        st.unpin(ent_id, || {
            // SAFETY: `sift_cache_tick` is infallible.
            unsafe { sift_cache_tick() }
        })
    });
    if delete_cx != 0 {
        // SAFETY: deletes retired context after last pin released.
        unsafe { sift_cache_delete_context(delete_cx as *mut HostMemCtx) };
    }
}

unsafe extern "C" fn dict_oldest_cb(_ctx: *mut c_void) -> u64 {
    state().lock().map_or(u64::MAX, |st| st.oldest_tick())
}

unsafe extern "C" fn dict_evict_one_cb(_ctx: *mut c_void) -> bool {
    let cx = state().lock().map_or(0, |mut st| st.evict_one());
    if cx != 0 {
        // SAFETY: deletes evicted entry's context outside lock.
        unsafe { sift_cache_delete_context(cx as *mut HostMemCtx) };
    }
    cx != 0
}

unsafe extern "C" fn dict_evict_all_cb(_ctx: *mut c_void) {
    let cxs = state()
        .lock()
        .map_or_else(|_| Vec::new(), |mut st| st.evict_all());
    for cx in cxs {
        // SAFETY: deletes evicted contexts outside lock.
        unsafe { sift_cache_delete_context(cx as *mut HostMemCtx) };
    }
}

unsafe extern "C" fn dict_bytes_cb(_ctx: *mut c_void) -> usize {
    let cx = state().lock().map_or(0, |st| st.cache_cx);
    if cx == 0 {
        0
    } else {
        // SAFETY: `cx` is the registered dictcache context.
        unsafe { sift_cache_cx_bytes(cx as *mut HostMemCtx) }
    }
}

pub(super) unsafe extern "C" fn dict_cached_built_cb(_d: *mut c_void, arg: *mut c_void) {
    let ent_id = arg as usize as u64;
    let (cx, stale, old_size) = {
        let Ok(st) = state().lock() else {
            return;
        };
        match st.by_id.get(&ent_id) {
            Some(e) => (e.cx, e.stale, e.size),
            None => return,
        }
    };
    if stale || cx == 0 {
        return;
    }
    // SAFETY: queries allocated memory of `cx`.
    let now = unsafe { sift_flip7_dc_mem_allocated(cx as *mut HostMemCtx) };
    let new_size = if now > old_size {
        if let Ok(mut st) = state().lock() {
            let delta = st.by_id.get_mut(&ent_id).map(|e| {
                if !e.stale && now > e.size {
                    let d = now - e.size;
                    e.size = now;
                    (d, e.size)
                } else {
                    (0, e.size)
                }
            });
            match delta {
                Some((d, sz)) => {
                    st.cache_bytes = st.cache_bytes.wrapping_add(d);
                    sz
                }
                None => return,
            }
        } else {
            return;
        }
    } else {
        old_size
    };
    // SAFETY: resyncs context with cache budget and enforces limit.
    unsafe { sift_cache_resync_context(cx as *mut c_void) };
    // SAFETY: reads budget limit and commits.
    let over =
        new_size > unsafe { sift_cache_limit_bytes() } / 2 || !unsafe { sift_cache_commit() };
    if over {
        let (det_cx, do_del) = state()
            .lock()
            .map_or((0, false), |mut st| st.detach_by_id(ent_id, true));
        if det_cx != 0 {
            if do_del {
                // SAFETY: deletes unpinned detached context.
                unsafe { sift_cache_delete_context(det_cx as *mut HostMemCtx) };
            } else {
                // SAFETY: retires pinned detached context.
                unsafe { sift_cache_retire_context(det_cx as *mut c_void) };
            }
        }
    }
}

pub(super) fn ensure_init() -> *mut HostMemCtx {
    let (mut cache_cx, mut need_dict_cx, mut need_by_rel_cx) =
        state().lock().map_or((0, false, false), |st| {
            if st.registered {
                (st.cache_cx, st.dict_table_cx == 0, st.by_rel_table_cx == 0)
            } else {
                (0, true, true)
            }
        });
    if cache_cx == 0 {
        // SAFETY: registers dictcache kind & relcache callback in PG.
        let cx = unsafe {
            sift_flip7_dc_register(
                dict_oldest_cb,
                dict_evict_one_cb,
                dict_evict_all_cb,
                dict_bytes_cb,
                on_relcache_changed,
            )
        };
        if cx.is_null() {
            return core::ptr::null_mut();
        }
        if let Ok(mut st) = state().lock() {
            st.cache_cx = cx as usize;
            st.registered = true;
            need_dict_cx = st.dict_table_cx == 0;
            need_by_rel_cx = st.by_rel_table_cx == 0;
        }
        cache_cx = cx as usize;
    }
    let parent = cache_cx as *mut HostMemCtx;
    let init_sub = |need: bool, name: &core::ffi::CStr, is_by_rel: bool| {
        if !need {
            return;
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: SIFT_HOST_TRY-guarded context creation under `cache_cx`.
        let cx = unsafe { sift_r3_cache_create_context_in_try(parent, name.as_ptr(), &mut eb) };
        if !cx.is_null()
            && let Ok(mut st) = state().lock()
        {
            let slot = if is_by_rel {
                &mut st.by_rel_table_cx
            } else {
                &mut st.dict_table_cx
            };
            if *slot == 0 {
                *slot = cx as usize;
            }
        }
    };
    init_sub(need_dict_cx, c"sift column dictionaries", false);
    init_sub(need_by_rel_cx, c"sift column dictionaries by index", true);
    parent
}

pub(super) fn find_and_pin(key: &DictKey, mcxt: *mut HostMemCtx) -> Option<*mut c_void> {
    let found = state().lock().ok().and_then(|mut st| {
        st.pin_lookup(key, || {
            // SAFETY: `sift_cache_tick` is infallible.
            unsafe { sift_cache_tick() }
        })
        .map(|(id, obj)| (id, obj as *mut c_void))
    });
    // SAFETY: records cache hit/miss stats.
    unsafe { sift_flip7_dc_note_hit(found.is_some()) };
    if let Some((id, obj)) = found {
        // SAFETY: registers reset callback on `mcxt`.
        unsafe { sift_flip7_dc_pin_register(mcxt, id, on_unpin) };
        Some(obj)
    } else {
        None
    }
}

pub(super) fn vacate_key(key: &DictKey) -> bool {
    let cx = {
        let Ok(mut st) = state().lock() else {
            return false;
        };
        let Some(&id) = st.entries.get(key) else {
            return true;
        };
        if st.by_id.get(&id).is_some_and(|e| e.pins > 0) {
            return false;
        }
        st.unlink_and_drop_id(id)
    };
    if cx != 0 {
        // SAFETY: deletes replaced unpinned entry's context.
        unsafe { sift_cache_delete_context(cx as *mut HostMemCtx) };
    }
    true
}

pub(super) fn insert_entry(
    key: DictKey,
    cx: *mut HostMemCtx,
    obj: *mut c_void,
    size: usize,
    mcxt: *mut HostMemCtx,
) -> (u64, bool) {
    let cache_cx = ensure_init();
    if cache_cx.is_null() {
        return (0, true);
    }
    // SAFETY: `sift_cache_tick` is infallible.
    let tick = unsafe { sift_cache_tick() };
    let id = match state().lock() {
        Ok(mut st) => st.insert_pinned(key, cx as usize, obj as usize, size, tick),
        Err(_) => return (0, true),
    };

    // SAFETY: adopts `cx` into `cache_cx` and enforces budget.
    unsafe { sift_cache_adopt_in(cx, cache_cx) };
    // SAFETY: commits budget check.
    if !unsafe { sift_cache_commit() } {
        if let Ok(mut st) = state().lock() {
            if let Some(e) = st.by_id.get_mut(&id) {
                e.pins = 0;
            }
            let _ = st.detach_by_id(id, false);
            st.by_id.remove(&id);
        }
        let parent = if mcxt.is_null() {
            // SAFETY: reads `CurrentMemoryContext`.
            unsafe { sift_flip7_dc_cur_mcxt() }
        } else {
            mcxt
        };
        // SAFETY: reparents `cx` back to caller's context.
        unsafe { sift_cache_adopt_in(cx, parent) };
        return (id, true);
    }

    if !mcxt.is_null() {
        // SAFETY: pins entry to `mcxt`.
        unsafe { sift_flip7_dc_pin_register(mcxt, id, on_unpin) };
    } else if let Ok(mut st) = state().lock()
        && let Some(e) = st.by_id.get_mut(&id)
    {
        e.pins = 0;
        let pair = (e.used, e.seq);
        st.eligible.insert(pair, id);
    }
    (id, false)
}

pub(super) fn obj_keep(key: DictKey, cx: *mut HostMemCtx, obj: *mut c_void, mcxt: *mut HostMemCtx) {
    // SAFETY: reads allocated bytes of `cx`.
    let size = unsafe { sift_flip7_dc_mem_allocated(cx) };
    let _ = ensure_init();
    // SAFETY: reads per-backend cache limit.
    let limit = unsafe { sift_cache_limit_bytes() };
    if !vacate_key(&key) || size > limit / 2 {
        return;
    }
    // SAFETY: requests room from global cache budget.
    if !unsafe { sift_cache_room(size) } {
        return;
    }
    let _ = insert_entry(key, cx, obj, size, mcxt);
}

pub(super) fn drop_rel_unpinned(loc: RelLoc, keep: Option<&HashSet<u64>>) -> Vec<usize> {
    state()
        .lock()
        .map_or_else(|_| Vec::new(), |mut st| st.drop_rel_unpinned(loc, keep))
}

pub(super) use crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_current as sift_flip7_dc_cur_mcxt;
