//! Public C-ABI entrypoints for segment dictionary/metadata cache (`src/col/dictcache.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use std::collections::HashSet;

use sift_abi::HostMemCtx;

use crate::root::col::dictcache::{
    AskEnt, DictKey, RELATIONS_CHANGED, RelLoc, dict_cached_built_cb, drop_rel_unpinned,
    ensure_init, find_and_pin, insert_entry, obj_keep, sift_cache_budget_explicit,
    sift_cache_commit, sift_cache_delete_context, sift_cache_limit_bytes,
    sift_cache_resync_context, sift_cache_retire_context, sift_cache_room,
    sift_flip7_dc_alloc_bisect, sift_flip7_dc_alloc_bisect_slots, sift_flip7_dc_alloc_lens,
    sift_flip7_dc_backend_cache_kb, sift_flip7_dc_dict_meta, sift_flip7_dc_dict_set_built,
    sift_flip7_dc_entry_key, sift_flip7_dc_head_matches, sift_flip7_dc_index_loc,
    sift_flip7_dc_mem_allocated, sift_flip7_dc_note_hit, sift_flip7_dc_rel_exists,
    sift_flip7_dc_seg_key, sift_flip7_dc_snap_gen, sift_flip7_dc_snap_info, state, vacate_key,
};
#[cfg(feature = "testing")]
use crate::root::col::dictcache::{sift_cdict_cache_stats, sift_stream_dict_stats};

use crate::col::types_host::sift_flip7_dc_retire_ring_slot;

const CDICT_SLOT_BYTES: usize = 20;
const CDICT_DEFAULT_BUDGET_BYTES: usize = 32 * 1024 * 1024;
const DICT_ASKS_KEPT: usize = 1024;
use sift_abi::col::DICT_PARSE_THRESHOLD as DICT_PARSE_AFTER;
const RETIRE_MEMO: usize = 32;
const BISECT_SLOTS_MAX: u32 = 8192;

const HEAD_COL: i32 = -1;
const ZONES_UNIT: u32 = u32::MAX - 1;
const BISECT_UNIT: u32 = u32::MAX - 2;
const SETS_UNIT: u32 = u32::MAX - 3;
const PTS_UNIT: u32 = u32::MAX - 4;
const GORDH_UNIT: u32 = u32::MAX - 5;
const SLOTS_UNIT: u32 = u32::MAX - 6;

#[cfg(feature = "testing")]
pub extern "C" fn sift_stream_dict_count(delta: c_int) {
    if delta > 0 {
        sift_stream_dict_stats
            .parsed
            .fetch_add(1, Ordering::Relaxed);
    }
    let prev = sift_stream_dict_stats
        .live
        .fetch_add(delta as i64 as u64, Ordering::Relaxed);
    let live = prev.wrapping_add_signed(delta as i64);
    sift_stream_dict_stats
        .peak
        .fetch_max(live, Ordering::Relaxed);
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_cdict_cache_bytes() -> usize {
    state().lock().map_or(0, |st| st.cache_bytes)
}

/// Retires unpinned cache entries belonging to generations no longer in `snap`.
///
/// # Safety
/// `index` and `snap` must be valid PostgreSQL / directory snapshot pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_retire(index: *const c_void, snap: *const c_void) {
    if state().lock().map_or(true, |st| !st.registered) {
        return;
    }
    if RELATIONS_CHANGED.swap(false, Ordering::AcqRel) {
        let rels: Vec<RelLoc> = state()
            .lock()
            .map_or_else(|_| Vec::new(), |st| st.by_rel.keys().copied().collect());
        for r in rels {
            // SAFETY: checks whether relfilenumber still maps to a live relation.
            if !unsafe { sift_flip7_dc_rel_exists(r.spc_oid, r.rel_number) } {
                for cx in drop_rel_unpinned(r, None) {
                    // SAFETY: deletes retired context outside lock.
                    unsafe { sift_cache_delete_context(cx as *mut HostMemCtx) };
                }
            }
        }
    }

    let (mut spc, mut db, mut relnum) = (0u32, 0u32, 0u32);
    // SAFETY: reads `index->rd_locator`.
    unsafe { sift_flip7_dc_index_loc(index, &mut spc, &mut db, &mut relnum) };
    let loc = RelLoc {
        spc_oid: spc,
        db_oid: db,
        rel_number: relnum,
    };
    let (mut version, mut nsegs) = (0u32, 0i32);
    // SAFETY: reads snapshot version and segment count.
    unsafe { sift_flip7_dc_snap_info(snap, &mut version, &mut nsegs) };

    let should_scan = {
        let Ok(mut st) = state().lock() else {
            return;
        };
        if let Some(slot) = st.retire_memo.iter_mut().find(|(r, _)| *r == loc) {
            if (version.wrapping_sub(slot.1) as i32) <= 0 {
                return;
            }
            slot.1 = version;
        } else {
            if st.retire_memo.len() < RETIRE_MEMO {
                st.retire_memo.resize(
                    RETIRE_MEMO,
                    (
                        RelLoc {
                            spc_oid: 0,
                            db_oid: 0,
                            rel_number: 0,
                        },
                        0,
                    ),
                );
            }
            // SAFETY: returns a ring slot in `0..RETIRE_MEMO`.
            let idx = (sift_flip7_dc_retire_ring_slot() as usize) % RETIRE_MEMO;
            st.retire_ring = st.retire_ring.wrapping_add(1);
            st.retire_memo[idx] = (loc, version);
        }
        st.by_rel.contains_key(&loc)
    };
    if !should_scan {
        return;
    }

    let mut live_gens = HashSet::with_capacity(nsegs.max(0) as usize);
    for i in 0..nsegs {
        // SAFETY: `i < nsegs`.
        live_gens.insert(unsafe { sift_flip7_dc_snap_gen(snap, i) });
    }
    for cx in drop_rel_unpinned(loc, Some(&live_gens)) {
        // SAFETY: deletes retired contexts outside lock.
        unsafe { sift_cache_delete_context(cx as *mut HostMemCtx) };
    }
}

/// Finds and pins a cached segment header matching `h`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_head_find(
    index: *const c_void,
    entry: *const c_void,
    h: *const c_void,
    mcxt: *mut HostMemCtx,
) -> *const c_void {
    if state().lock().map_or(true, |st| !st.registered) {
        return ptr::null();
    }
    let mut k = DictKey::default();
    // SAFETY: fills `DictKey` from `index` and `entry`.
    unsafe { sift_flip7_dc_entry_key(index, entry, HEAD_COL, u32::MAX, &mut k) };

    let matched = {
        let Ok(st) = state().lock() else {
            return ptr::null();
        };
        st.entries
            .get(&k)
            .and_then(|id| st.by_id.get(id))
            .map(|e| e.obj as *const c_void)
    };
    let Some(hd) = matched else {
        // SAFETY: records cache miss.
        unsafe { sift_flip7_dc_note_hit(false) };
        return ptr::null();
    };
    // SAFETY: verifies header bytes match `h`.
    if !unsafe { sift_flip7_dc_head_matches(hd, h) } {
        // SAFETY: records cache lookup hit before header mismatch.
        unsafe { sift_flip7_dc_note_hit(true) };
        return ptr::null();
    }
    let Some(pinned) = find_and_pin(&k, mcxt) else {
        return ptr::null();
    };
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats
        .head_hits
        .fetch_add(1, Ordering::Relaxed);
    pinned
}

/// Keeps a parsed segment head in cache under `(index, entry)`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_head_keep(
    index: *const c_void,
    entry: *const c_void,
    cx: *mut HostMemCtx,
    hd: *mut c_void,
    mcxt: *mut HostMemCtx,
) {
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats
        .head_loads
        .fetch_add(1, Ordering::Relaxed);
    let mut k = DictKey::default();
    // SAFETY: builds `DictKey`.
    unsafe { sift_flip7_dc_entry_key(index, entry, HEAD_COL, u32::MAX, &mut k) };
    obj_keep(k, cx, hd, mcxt);
}

unsafe fn leaf_find(seg: *const c_void, col: c_int, unit: u32) -> *mut c_void {
    if state().lock().map_or(true, |st| !st.registered) {
        return ptr::null_mut();
    }
    let mut k = DictKey::default();
    let mut mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey` and `seg->mcxt`.
    unsafe { sift_flip7_dc_seg_key(seg, col, unit, &mut k, &mut mcxt) };
    find_and_pin(&k, mcxt).unwrap_or(ptr::null_mut())
}

unsafe fn leaf_keep(
    seg: *const c_void,
    col: c_int,
    unit: u32,
    cx: *mut HostMemCtx,
    obj: *mut c_void,
) {
    let mut k = DictKey::default();
    let mut mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey` and `seg->mcxt`.
    unsafe { sift_flip7_dc_seg_key(seg, col, unit, &mut k, &mut mcxt) };
    obj_keep(k, cx, obj, mcxt);
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_zones_find(seg: *const c_void, col: c_int) -> *mut c_void {
    // SAFETY: delegates to `leaf_find`.
    let z = unsafe { leaf_find(seg, col, ZONES_UNIT) };
    #[cfg(feature = "testing")]
    if !z.is_null() {
        sift_cdict_cache_stats
            .zone_hits
            .fetch_add(1, Ordering::Relaxed);
    }
    z
}

/// # Safety
/// `seg`, `cx`, and `z` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_zones_keep(
    seg: *const c_void,
    col: c_int,
    cx: *mut HostMemCtx,
    z: *mut c_void,
) {
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats
        .zone_loads
        .fetch_add(1, Ordering::Relaxed);
    // SAFETY: delegates to `leaf_keep`.
    unsafe { leaf_keep(seg, col, ZONES_UNIT, cx, z) };
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_pts_find(seg: *const c_void) -> *mut c_void {
    // SAFETY: delegates to `leaf_find`.
    unsafe { leaf_find(seg, HEAD_COL, PTS_UNIT) }
}

/// # Safety
/// `seg`, `cx`, and `p` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_pts_keep(
    seg: *const c_void,
    cx: *mut HostMemCtx,
    p: *mut c_void,
) {
    // SAFETY: delegates to `leaf_keep`.
    unsafe { leaf_keep(seg, HEAD_COL, PTS_UNIT, cx, p) };
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_gordh_find(seg: *const c_void, col: c_int) -> *mut c_void {
    // SAFETY: delegates to `leaf_find`.
    unsafe { leaf_find(seg, col, GORDH_UNIT) }
}

/// # Safety
/// `seg`, `cx`, and `h` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_gordh_keep(
    seg: *const c_void,
    col: c_int,
    cx: *mut HostMemCtx,
    h: *mut c_void,
) {
    // SAFETY: delegates to `leaf_keep`.
    unsafe { leaf_keep(seg, col, GORDH_UNIT, cx, h) };
}

/// Accounts for additional bytes allocated inside a cached `SegGOrdHead` context.
///
/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_gordh_grew(seg: *const c_void, col: c_int, bytes: usize) {
    let mut k = DictKey::default();
    let mut mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey`.
    unsafe { sift_flip7_dc_seg_key(seg, col, GORDH_UNIT, &mut k, &mut mcxt) };

    let found = {
        let Ok(mut st) = state().lock() else {
            return;
        };
        if let Some(&id) = st.entries.get(&k) {
            let pair = st.by_id.get_mut(&id).map(|e| {
                e.size = e.size.wrapping_add(bytes);
                (e.cx, e.size)
            });
            if let Some((cx, sz)) = pair {
                st.cache_bytes = st.cache_bytes.wrapping_add(bytes);
                Some((id, cx, sz))
            } else {
                None
            }
        } else {
            None
        }
    };
    let Some((id, cx, sz)) = found else {
        return;
    };
    // SAFETY: resyncs context and enforces budget.
    unsafe { sift_cache_resync_context(cx as *mut c_void) };
    // SAFETY: checks cap and commits.
    if sz > unsafe { sift_cache_limit_bytes() } / 2 || !unsafe { sift_cache_commit() } {
        let (det_cx, do_del) = state()
            .lock()
            .map_or((0, false), |mut st| st.detach_by_id(id, true));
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

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_sets_find(seg: *const c_void, col: c_int) -> *mut c_void {
    // SAFETY: delegates to `leaf_find`.
    unsafe { leaf_find(seg, col, SETS_UNIT) }
}

/// # Safety
/// `seg`, `cx`, and `sets` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_sets_keep(
    seg: *const c_void,
    col: c_int,
    cx: *mut HostMemCtx,
    sets: *mut c_void,
) {
    // SAFETY: delegates to `leaf_keep`.
    unsafe { leaf_keep(seg, col, SETS_UNIT, cx, sets) };
}

unsafe fn with_ask_ent<R>(seg: *const c_void, col: c_int, f: impl FnOnce(&mut AskEnt) -> R) -> R {
    let _ = ensure_init();
    let mut k = DictKey::default();
    let mut mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey`.
    unsafe { sift_flip7_dc_seg_key(seg, col, u32::MAX, &mut k, &mut mcxt) };
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    if guard.asks.len() >= DICT_ASKS_KEPT && !guard.asks.contains_key(&k) {
        guard.asks.clear();
    }
    let ent = guard.asks.entry(k).or_default();
    f(ent)
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dict_asked(seg: *const c_void, col: c_int) -> u32 {
    // SAFETY: `seg` is valid.
    unsafe {
        with_ask_ent(seg, col, |e| {
            e.asks = e.asks.wrapping_add(1);
            e.asks
        })
    }
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dict_spent(seg: *const c_void, col: c_int, add: u64) -> u64 {
    // SAFETY: `seg` is valid.
    unsafe {
        with_ask_ent(seg, col, |e| {
            e.spent = e.spent.wrapping_add(add);
            e.spent
        })
    }
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dict_nokeep(seg: *const c_void, col: c_int) -> bool {
    // SAFETY: `seg` is valid.
    unsafe { with_ask_ent(seg, col, |e| e.nokeep) }
}

/// Returns the dictionary cache budget for Format 1 writer heuristics.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cdict_cache_budget() -> usize {
    // SAFETY: queries cache budget GUCs via C helpers.
    let limit = unsafe { sift_cache_limit_bytes() };
    // SAFETY: queries budget explicit flag.
    let explicit = unsafe { sift_cache_budget_explicit() };
    // SAFETY: queries backend_cache_kb GUC.
    let cache_kb = unsafe { sift_flip7_dc_backend_cache_kb() };
    if !explicit && cache_kb > 0 {
        limit.max(CDICT_DEFAULT_BUDGET_BYTES)
    } else {
        limit
    }
}

/// Estimates parsed byte size of a dictionary of `n` strings taking `nbytes`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cdict_parsed_bytes(nbytes: usize, n: u32) -> usize {
    nbytes + (n as usize) * (size_of::<u32>() + CDICT_SLOT_BYTES)
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dict_heavy(seg: *const c_void, col: c_int, spent: u64) {
    // SAFETY: `seg` is valid.
    unsafe {
        with_ask_ent(seg, col, |e| {
            e.asks = e.asks.max(DICT_PARSE_AFTER);
            e.spent = e.spent.max(spent);
        });
    }
}

/// Peeks a cached `SiftCDict` for `(seg, col)` without loading from disk.
///
/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dict_peek(seg: *const c_void, col: c_int) -> *mut c_void {
    let mut k = DictKey::default();
    let mut mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey` and `seg->mcxt`.
    unsafe { sift_flip7_dc_seg_key(seg, col, u32::MAX, &mut k, &mut mcxt) };
    let res = find_and_pin(&k, mcxt);
    #[cfg(feature = "testing")]
    if res.is_some() {
        sift_cdict_cache_stats.hits.fetch_add(1, Ordering::Relaxed);
    }
    res.unwrap_or(ptr::null_mut())
}

/// Stores a newly loaded `SiftCDict` into the cache (called by C `sift_cseg_dict_cached`).
///
/// # Safety
/// `seg`, `cx`, and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dict_keep(
    seg: *const c_void,
    col: c_int,
    cx: *mut HostMemCtx,
    d: *mut c_void,
) -> *mut c_void {
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats.loads.fetch_add(1, Ordering::Relaxed);
    let _ = ensure_init();
    let mut k = DictKey::default();
    let mut seg_mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey` and `seg->mcxt`.
    unsafe { sift_flip7_dc_seg_key(seg, col, u32::MAX, &mut k, &mut seg_mcxt) };
    let mut n = 0u32;
    let mut needs_built_cb = false;
    // SAFETY: reads `d->n`, `d->slots`, `d->sorted`.
    unsafe { sift_flip7_dc_dict_meta(d, &mut n, &mut needs_built_cb) };
    // SAFETY: queries allocated bytes in `cx`.
    let size = unsafe { sift_flip7_dc_mem_allocated(cx) } + (n as usize) * CDICT_SLOT_BYTES;
    // SAFETY: checks cap and requests room.
    if size > unsafe { sift_cache_limit_bytes() } / 2 || !unsafe { sift_cache_room(size) } {
        // SAFETY: marks `nokeep` in asks map.
        unsafe { with_ask_ent(seg, col, |e| e.nokeep = true) };
        return d;
    }
    let (id, stale) = insert_entry(k, cx, d, size, seg_mcxt);
    if !stale && needs_built_cb {
        // SAFETY: installs lazy build resync callback on `d`.
        unsafe {
            sift_flip7_dc_dict_set_built(d, dict_cached_built_cb, id as usize as *mut c_void)
        };
    }
    d
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_bisect_find(seg: *const c_void, col: c_int) -> *mut c_void {
    // SAFETY: delegates to `leaf_find`.
    unsafe { leaf_find(seg, col, BISECT_UNIT) }
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_bisect(seg: *const c_void, col: c_int) -> *mut c_void {
    // SAFETY: checks cache first.
    let existing = unsafe { sift_cseg_bisect_find(seg, col) };
    if !existing.is_null() {
        return existing;
    }
    let mut k = DictKey::default();
    let mut seg_mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `seg->mcxt`.
    unsafe { sift_flip7_dc_seg_key(seg, col, BISECT_UNIT, &mut k, &mut seg_mcxt) };
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: allocates `SiftCBisect` in a child context of `seg_mcxt`.
    let b = unsafe { sift_flip7_dc_alloc_bisect(seg_mcxt, &mut cx) };
    if !b.is_null() && !cx.is_null() {
        obj_keep(k, cx, b, seg_mcxt);
    }
    b
}

/// # Safety
/// `seg` must be a valid `SiftColSegment`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_bisect_slots(
    seg: *const c_void,
    col: c_int,
    n: u32,
) -> *mut c_void {
    // SAFETY: checks cache first.
    let existing = unsafe { leaf_find(seg, col, SLOTS_UNIT) };
    if !existing.is_null() {
        return existing;
    }
    let mut slots = 256u32;
    while slots < BISECT_SLOTS_MAX && slots < n / 4 {
        slots *= 2;
    }
    let mut k = DictKey::default();
    let mut seg_mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `seg->mcxt`.
    unsafe { sift_flip7_dc_seg_key(seg, col, SLOTS_UNIT, &mut k, &mut seg_mcxt) };
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: allocates `SiftCBisectSlots` in a child context of `seg_mcxt`.
    let t = unsafe { sift_flip7_dc_alloc_bisect_slots(seg_mcxt, slots, &mut cx) };
    if !t.is_null() && !cx.is_null() {
        obj_keep(k, cx, t, seg_mcxt);
    }
    t
}

/// # Safety
/// `seg` and `arena` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_lens_find(
    seg: *const c_void,
    unit: u32,
    col: c_int,
    arena: *mut HostMemCtx,
) -> *const c_void {
    if state().lock().map_or(true, |st| !st.registered) {
        return ptr::null();
    }
    let mut k = DictKey::default();
    let mut seg_mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey`.
    unsafe { sift_flip7_dc_seg_key(seg, col, unit, &mut k, &mut seg_mcxt) };
    let res = find_and_pin(&k, arena);
    #[cfg(feature = "testing")]
    if res.is_some() {
        sift_cdict_cache_stats.hits.fetch_add(1, Ordering::Relaxed);
    }
    res.unwrap_or(ptr::null_mut())
}

/// # Safety
/// `seg` and `counts` must be valid pointers (`counts` of length `n`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_lens_keep(
    seg: *const c_void,
    unit: u32,
    col: c_int,
    n: u32,
    counts: *const u32,
    nelems: u32,
) {
    let _ = ensure_init();
    let mut k = DictKey::default();
    let mut seg_mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: extracts `DictKey`.
    unsafe { sift_flip7_dc_seg_key(seg, col, unit, &mut k, &mut seg_mcxt) };
    let slice = if n > 0 && !counts.is_null() {
        // SAFETY: `counts` has `n` readable elements.
        unsafe { core::slice::from_raw_parts(counts, n as usize) }
    } else {
        &[]
    };
    if slice.iter().any(|&c| c > u16::MAX as u32) {
        return;
    }
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let mut size = 0usize;
    let est = 16 + (n as usize) * size_of::<u16>();
    // SAFETY: reads per-backend cache limit.
    let limit = unsafe { sift_cache_limit_bytes() };
    if est > limit / 2 || !vacate_key(&k) {
        return;
    }
    // SAFETY: requests room from cache budget.
    if !unsafe { sift_cache_room(est) } {
        return;
    }
    // SAFETY: allocates `SiftCLens` in a new child context.
    let l = unsafe { sift_flip7_dc_alloc_lens(n, counts, nelems, &mut cx, &mut size) };
    if l.is_null() || cx.is_null() {
        return;
    }
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats.loads.fetch_add(1, Ordering::Relaxed);
    let _ = insert_entry(k, cx, l, size, ptr::null_mut());
}
