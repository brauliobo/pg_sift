//! Live Rust FFI implementations replacing `src/col/f2/scope/{over_cache.c,probe_cache.c}`.

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use std::cell::RefCell;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::caches::{
    CGonePartsKey, CProbeEnv, CSiftScopeSpan, CacheCounts, CacheKind, GONE_SLOTS,
    PROBE_CACHE_SLOTS, sift_cache_adopt, sift_cache_adopt_in, sift_cache_delete_context,
    sift_cache_limit_bytes, sift_cache_register, sift_cache_room,
    sift_f2b_hook_cache_create_cx_in_current, sift_f2b_hook_gone_parts_key,
    sift_f2b_hook_probe_env, sift_f2b_hook_probe_register_syscache, sift_f2b_hook_scube_bytes,
    sift_f2b_hook_scube_copy, sift_f2b_hook_scube_copy_in_cx,
};
use super::hot_cache::CSiftScopeNeedMask;
use super::misc_utils::{sift_scope_xs, xs_on};
use super::{CRelFileLocator, host_palloc};
use crate::c_host::sift_host_alloc;
use crate::ffi_guard;
use crate::host::sift_pin_cache_bytes;
use crate::host::sift_pin_cache_claim;
use crate::host::sift_pin_cache_drop_all;
use crate::host::sift_pin_cache_evict_one;
use crate::host::sift_pin_cache_fill;
use crate::host::sift_pin_cache_oldest;
use crate::host::sift_pin_cache_touch;
use crate::host::sift_snap_vis_bytes;
use crate::host::sift_snap_vis_copy;
use crate::host::sift_snap_vis_equal;
use crate::shared::PgMemCtxCallback;
use crate::shared::SiftCacheSlot;
use crate::shared::SiftPinCache;
use sift_pg_base::abi::engine::SiftSnapVisKey;

use crate::host::flip7_mcxt_register_cb;

/* ---- 2. over_cache.c ---- */

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct GoneKey {
    key: i64,
    lo: i64,
    hi: i64,
    all: bool,
    hi_open: bool,
}

impl GoneKey {
    fn from_span(key: i64, span: CSiftScopeSpan) -> Self {
        if span.all {
            Self {
                key,
                lo: 0,
                hi: 0,
                all: true,
                hi_open: false,
            }
        } else {
            Self {
                key,
                lo: span.lo,
                hi: span.hi,
                all: false,
                hi_open: span.hi_open,
            }
        }
    }
}

struct GoneEntry {
    cx: *mut HostMemCtx,
    cube: *mut c_void,
}

#[repr(C)]
struct GoneCacheSlot {
    slot: SiftCacheSlot,
    locator: CRelFileLocator,
    summary: CRelFileLocator,
    version: u64,
    gen_id: u64,
    vis: SiftSnapVisKey,
    ord: i32,
    leaf: i32,
    path_meas: [u64; 2],
    need: CSiftScopeNeedMask,
    cubes: *mut HashMap<GoneKey, GoneEntry>,
}

struct GoneProbeCacheState {
    registered: bool,
    counts: CacheCounts,
    slots: Box<[GoneCacheSlot; GONE_SLOTS]>,
    pool: Box<SiftPinCache>,
}

unsafe extern "C" fn gone_release_slot(s: *mut SiftCacheSlot) {
    crate::ffi_catch_or!((), {
        if s.is_null() {
            return;
        }
        // SAFETY: `s` is at offset 0 of `GoneCacheSlot`.
        let g = unsafe { &mut *(s.cast::<GoneCacheSlot>()) };
        if !g.cubes.is_null() {
            // SAFETY: drops the `Box<HashMap>` owned by this slot.
            let _ = unsafe { Box::from_raw(g.cubes) };
            g.cubes = ptr::null_mut();
        }
        let cx = g.slot.cx;
        // SAFETY: zeroes the entire slot (matching `sift_pin_cache_drop`'s default path,
        // which returns early after calling a custom `release` hook).
        unsafe { ptr::write_bytes(s.cast::<u8>(), 0, size_of::<GoneCacheSlot>()) };
        if !cx.is_null() {
            // SAFETY: deletes slot's owned memory context and any child cube contexts.
            unsafe { sift_cache_delete_context(cx) };
        }
    });
}

impl Drop for GoneProbeCacheState {
    fn drop(&mut self) {
        for s in self.slots.iter_mut() {
            if !s.cubes.is_null() {
                // SAFETY: `s.cubes` was created by `Box::into_raw` and has not been freed yet.
                let _ = unsafe { Box::from_raw(s.cubes) };
                s.cubes = ptr::null_mut();
            }
        }
    }
}

unsafe extern "C" fn gone_mcxt_drop_cubes(arg: *mut c_void) {
    crate::ffi_catch_or!((), {
        if arg.is_null() {
            return;
        }
        let target_cx = arg.cast::<HostMemCtx>();
        let _ = GONE.try_with(|cell| {
            let Ok(mut g) = cell.try_borrow_mut() else {
                return;
            };
            let Some(st) = g.as_mut() else {
                return;
            };
            for s in st.slots.iter_mut() {
                if s.slot.cx == target_cx && !s.cubes.is_null() {
                    // SAFETY: drops the `Box<HashMap>` owned by this slot when `cx` is deleted.
                    let _ = unsafe { Box::from_raw(s.cubes) };
                    s.cubes = ptr::null_mut();
                }
            }
        });
    });
}

impl GoneProbeCacheState {
    fn new() -> Self {
        // SAFETY: zero-initializing `#[repr(C)]` slot array and `SiftPinCache`.
        let mut slots: Box<[GoneCacheSlot; GONE_SLOTS]> = unsafe { Box::new(core::mem::zeroed()) };
        // SAFETY: zero-initializing `SiftPinCache`.
        let mut pool: Box<SiftPinCache> = unsafe { Box::new(core::mem::zeroed()) };
        pool.slots = slots.as_mut_ptr().cast();
        pool.stride = size_of::<GoneCacheSlot>();
        pool.n = GONE_SLOTS as i32;
        pool.release = Some(gone_release_slot);
        Self {
            registered: false,
            counts: CacheCounts { hits: 0, misses: 0 },
            slots,
            pool,
        }
    }
}

thread_local! {
    static GONE: RefCell<Option<Box<GoneProbeCacheState>>> = const { RefCell::new(None) };
}

fn with_gone<R>(f: impl FnOnce(&mut GoneProbeCacheState) -> R) -> R {
    GONE.with(|cell| {
        let mut g = cell.borrow_mut();
        let st = g.get_or_insert_with(|| Box::new(GoneProbeCacheState::new()));
        f(st)
    })
}

fn try_with_gone<R>(f: impl FnOnce(&mut GoneProbeCacheState) -> R) -> Option<R> {
    GONE.with(|cell| {
        let Ok(mut g) = cell.try_borrow_mut() else {
            return None;
        };
        let st = g.get_or_insert_with(|| Box::new(GoneProbeCacheState::new()));
        Some(f(st))
    })
}

unsafe extern "C" fn gone_oldest_cb(_ctx: *mut c_void) -> u64 {
    crate::ffi_catch_or!(u64::MAX, {
        try_with_gone(|st| {
            // SAFETY: `st.pool` is valid.
            unsafe { sift_pin_cache_oldest((&raw mut *st.pool).cast()) }
        })
        .unwrap_or(u64::MAX)
    })
}

unsafe extern "C" fn gone_evict_one_cb(_ctx: *mut c_void) -> bool {
    crate::ffi_catch_or!(false, {
        try_with_gone(|st| {
            // SAFETY: `st.pool` is valid.
            unsafe { sift_pin_cache_evict_one((&raw mut *st.pool).cast()) }
        })
        .unwrap_or(false)
    })
}

unsafe extern "C" fn gone_evict_all_cb(_ctx: *mut c_void) {
    crate::ffi_catch_or!((), {
        let _ = try_with_gone(|st| {
            // SAFETY: `st.pool` is valid.
            unsafe { sift_pin_cache_drop_all((&raw mut *st.pool).cast()) };
        });
    });
}

unsafe extern "C" fn gone_bytes_cb(_ctx: *mut c_void) -> usize {
    crate::ffi_catch_or!(0, {
        try_with_gone(|st| {
            // SAFETY: `st.pool` is valid.
            unsafe { sift_pin_cache_bytes((&raw mut *st.pool).cast()) }
        })
        .unwrap_or(0)
    })
}

fn gone_ensure_registered() {
    let counts = with_gone(|st| {
        (!st.registered).then(|| {
            st.registered = true;
            (&raw mut st.counts).cast::<c_void>()
        })
    });
    super::caches::register_once(
        counts,
        c"scope_exclusions",
        gone_oldest_cb,
        gone_evict_one_cb,
        gone_evict_all_cb,
        gone_bytes_cb,
        None,
    );
}

fn gone_need_covers(have: &CSiftScopeNeedMask, want: &CSiftScopeNeedMask) -> bool {
    (have.meas_mask[0] & want.meas_mask[0]) == want.meas_mask[0]
        && (have.meas_mask[1] & want.meas_mask[1]) == want.meas_mask[1]
        && (have.dim_mask & want.dim_mask) == want.dim_mask
        && (have.map_mask[0] & want.map_mask[0]) == want.map_mask[0]
        && (have.map_mask[1] & want.map_mask[1]) == want.map_mask[1]
        && (have.rollup_mask & want.rollup_mask) == want.rollup_mask
}

fn gone_need_eq(a: &CSiftScopeNeedMask, b: &CSiftScopeNeedMask) -> bool {
    a.meas_mask == b.meas_mask
        && a.dim_mask == b.dim_mask
        && a.map_mask == b.map_mask
        && a.rollup_mask == b.rollup_mask
}

fn gone_slot_matches(c: &GoneCacheSlot, pk: &CGonePartsKey, exact_need: bool) -> bool {
    if !c.slot.in_use
        || c.slot.stale
        || c.locator != pk.locator
        || c.summary != pk.summary
        || c.version != pk.version
        || c.gen_id != pk.gen_id
        || c.ord != pk.ord
        || c.leaf != pk.leaf
        || c.path_meas != pk.path_meas
    {
        return false;
    }
    let need_ok = if exact_need {
        gone_need_eq(&c.need, &pk.need)
    } else {
        gone_need_covers(&c.need, &pk.need)
    };
    // SAFETY: `sift_snap_vis_equal` validates `pk.snap`.
    need_ok && unsafe { sift_snap_vis_equal(&raw const c.vis, pk.snap) }
}

/// Replaces `sift_f2s_gone_cache_put` (`src/col/f2/scope/over_cache.c`).
///
/// # Safety
/// `p` and `err` must be valid; `cube` may be null.
pub(crate) unsafe fn sift_rs_f2b_gone_cache_put(
    p: *const c_void,
    key: i64,
    span: CSiftScopeSpan,
    cube: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut pk = CGonePartsKey::default();
        // SAFETY: reads `SiftF2ScopeParts` key fields.
        unsafe { sift_f2b_hook_gone_parts_key(p, &mut pk) };
        let need_bytes = if cube.is_null() {
            size_of::<GoneEntry>()
        } else {
            // SAFETY: pure cube byte size query.
            unsafe { sift_f2b_hook_scube_bytes(cube) }
        };
        let mut cube_cx: *mut HostMemCtx = ptr::null_mut();
        let mut cube_copy: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        gone_ensure_registered();
        // SAFETY: checks cache budget room with `GONE` unborrowed.
        if !unsafe { sift_cache_room(need_bytes) } {
            return Ok(());
        }
        let existing = with_gone(|st| {
            for s in st.slots.iter_mut() {
                if gone_slot_matches(s, &pk, true) {
                    return Some((s as *mut GoneCacheSlot, s.slot.cx));
                }
            }
            None
        });
        let (slot_ptr, slot_cx) = if let Some(pair) = existing {
            pair
        } else {
            let mut cx: *mut HostMemCtx = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates PG cache context inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_cache_create_cx_in_current(
                        c"sift cache scope exclusions".as_ptr(),
                        &mut cx,
                        eb,
                    )
                }
            })?;
            // SAFETY: `pk.snap` is a valid PG Snapshot.
            let xbytes = unsafe { sift_snap_vis_bytes(pk.snap) };
            let xids = if xbytes > 0 {
                // SAFETY: allocates xid array inside `cx`.
                let xp = unsafe { sift_host_alloc(cx, ptr::null_mut(), xbytes, 4, false, &mut eb) };
                if xp.is_null() {
                    // SAFETY: frees `cx` on OOM.
                    unsafe { sift_cache_delete_context(cx) };
                    return Err(sift_host::SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
                }
                xp.cast::<u32>()
            } else {
                ptr::null_mut()
            };
            // SAFETY: allocates `PgMemCtxCallback` inside `cx` so external context
            // deletion also frees `(*c).cubes`.
            let drop_cb = unsafe {
                sift_host_alloc(
                    cx,
                    ptr::null_mut(),
                    size_of::<PgMemCtxCallback>(),
                    8,
                    true,
                    &mut eb,
                )
            }
            .cast::<PgMemCtxCallback>();
            if drop_cb.is_null() {
                // SAFETY: frees `cx` on OOM.
                unsafe { sift_cache_delete_context(cx) };
                return Err(sift_host::SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
            }
            // SAFETY: registers reset/delete callback on `cx` using `cx` as an opaque tag.
            unsafe {
                flip7_mcxt_register_cb(cx, drop_cb, gone_mcxt_drop_cubes, cx.cast::<c_void>());
            }
            // SAFETY: copies snapshot visibility key.
            let vis = unsafe { sift_snap_vis_copy(pk.snap, xids) };
            // SAFETY: adopts `cx` into cache hierarchy with `GONE` unborrowed.
            unsafe { sift_cache_adopt(cx) };
            let claimed = with_gone(|st| {
                let pool = &raw mut *st.pool;
                // SAFETY: claims slot from `gone_pool`.
                let c = unsafe { sift_pin_cache_claim(pool) }.cast::<GoneCacheSlot>();
                if c.is_null() {
                    return None;
                }
                // SAFETY: initializes claimed `GoneCacheSlot`.
                unsafe {
                    sift_pin_cache_fill(pool, &raw mut (*c).slot, cx);
                    (*c).locator = pk.locator;
                    (*c).summary = pk.summary;
                    (*c).version = pk.version;
                    (*c).gen_id = pk.gen_id;
                    (*c).vis = vis;
                    (*c).ord = pk.ord;
                    (*c).leaf = pk.leaf;
                    (*c).path_meas = pk.path_meas;
                    (*c).need = pk.need;
                    (*c).cubes = Box::into_raw(Box::new(HashMap::new()));
                }
                Some((c, cx))
            });
            let Some(pair) = claimed else {
                // SAFETY: deletes unowned `cx` when all slots are pinned.
                unsafe { sift_cache_delete_context(cx) };
                return Ok(());
            };
            pair
        };
        if !cube.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: allocates child context and copies cube inside `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_scube_copy_in_cx(cube, &mut cube_cx, &mut cube_copy, eb) }
            })?;
            if !cube_cx.is_null() {
                // SAFETY: adopts `cube_cx` under `slot_cx` with `GONE` unborrowed.
                unsafe { sift_cache_adopt_in(cube_cx, slot_cx) };
            }
        }
        let gk = GoneKey::from_span(key, span);
        let (old_cx, commit_info) = with_gone(|st| {
            let pool = &raw mut *st.pool;
            // SAFETY: `slot_ptr` points into `st.slots`; verify it is still live.
            unsafe {
                if !(*slot_ptr).slot.in_use
                    || (*slot_ptr).slot.cx != slot_cx
                    || (*slot_ptr).cubes.is_null()
                {
                    return (cube_cx, None);
                }
                let map = &mut *(*slot_ptr).cubes;
                let old_cx = map
                    .insert(
                        gk,
                        GoneEntry {
                            cx: cube_cx,
                            cube: cube_copy,
                        },
                    )
                    .map_or(ptr::null_mut(), |old| old.cx);
                sift_pin_cache_touch(pool, &raw mut (*slot_ptr).slot);
                (old_cx, Some((pool, (*slot_ptr).slot.used)))
            }
        });
        if !old_cx.is_null() {
            // SAFETY: deletes replaced or orphaned cube context with `GONE` unborrowed.
            unsafe { sift_cache_delete_context(old_cx) };
        }
        if let Some((pool, used)) = commit_info {
            super::caches::commit_or_drop_slot(|| {
                with_gone(|_| {
                    // SAFETY: verifies slot identity before drop.
                    unsafe {
                        super::caches::drop_if_unchanged(
                            pool,
                            &raw mut (*slot_ptr).slot,
                            slot_cx,
                            used,
                        );
                    }
                })
            });
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_gone_cache_has` (`src/col/f2/scope/over_cache.c`).
///
/// # Safety
/// `p` must be a valid `const SiftF2ScopeParts *`.
pub(crate) unsafe fn sift_f2s_gone_cache_has(
    p: *const c_void,
    key: i64,
    span: CSiftScopeSpan,
) -> bool {
    let mut pk = CGonePartsKey::default();
    // SAFETY: reads `SiftF2ScopeParts` key fields.
    unsafe { sift_f2b_hook_gone_parts_key(p, &mut pk) };
    let gk = GoneKey::from_span(key, span);
    with_gone(|st| {
        let pool = &raw mut *st.pool;
        for c in st.slots.iter_mut() {
            if gone_slot_matches(c, &pk, false) && !c.cubes.is_null() {
                // SAFETY: `c.cubes` is valid.
                if unsafe { (*c.cubes).contains_key(&gk) } {
                    // SAFETY: updates hit counter and LRU tick.
                    unsafe {
                        st.counts.hits += 1;
                        sift_pin_cache_touch(pool, &raw mut c.slot);
                    }
                    return true;
                }
            }
        }
        st.counts.misses += 1;
        false
    })
}

/// Replaces `sift_f2s_gone_cache_get` (`src/col/f2/scope/over_cache.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_gone_cache_get(
    p: *const c_void,
    key: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
    result_out: *mut i32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut pk = CGonePartsKey::default();
        // SAFETY: reads `SiftF2ScopeParts` key fields.
        unsafe { sift_f2b_hook_gone_parts_key(p, &mut pk) };
        let gk = GoneKey::from_span(key, span);
        let hit_cube: Option<*mut c_void> = with_gone(|st| {
            let pool = &raw mut *st.pool;
            for c in st.slots.iter_mut() {
                if gone_slot_matches(c, &pk, false) && !c.cubes.is_null() {
                    // SAFETY: `c.cubes` is valid.
                    if let Some(ent) = unsafe { (*c.cubes).get(&gk) } {
                        let cb = ent.cube;
                        // SAFETY: updates hit counter, EXPLAIN stats, and LRU tick.
                        unsafe {
                            st.counts.hits += 1;
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).gone.hit += 1;
                            }
                            sift_pin_cache_touch(pool, &raw mut c.slot);
                        }
                        return Some(cb);
                    }
                }
            }
            st.counts.misses += 1;
            if xs_on() {
                // SAFETY: updates miss counter.
                unsafe { (*sift_scope_xs.as_ptr()).gone.miss += 1 };
            }
            None
        });
        let Some(cb) = hit_cube else {
            // SAFETY: `found_out` is writable.
            unsafe { *found_out = false };
            return Ok(());
        };
        // SIFT_GONE_NONE = 0, SIFT_GONE_ROWS = 1
        // SAFETY: `result_out` is writable.
        unsafe { *result_out = if cb.is_null() { 0 } else { 1 } };
        if !cb.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded `sift_scube_copy`.
                unsafe { sift_f2b_hook_scube_copy(out, cb, eb) }
            })?;
        }
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = true };
        Ok(())
    })
}

/* ---- 3. probe_cache.c ---- */

#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct ProbeKey {
    relid: u32,
    ix_oid: u32,
    a_att: i16,
    b_att: i16,
    key: i64,
}

struct OverlayProbeEntry {
    rel_loc: CRelFileLocator,
    ix_loc: CRelFileLocator,
    rel_hash: u32,
    ix_hash: u32,
    vis: SiftSnapVisKey,
    _xids: Vec<u32>,
    curcid: u32,
    cmd_id: u32,
    nest_level: i32,
    sub_xid: u32,
    top_xid: u32,
    members: Vec<i64>,
    used: u64,
}

struct ProbeState {
    registered: bool,
    clock: u64,
    map: HashMap<ProbeKey, OverlayProbeEntry>,
}

thread_local! {
    static PROBE: RefCell<ProbeState> = RefCell::new(ProbeState {
        registered: false,
        clock: 0,
        map: HashMap::new(),
    });
}

unsafe extern "C" fn probe_oldest_cb(_ctx: *mut c_void) -> u64 {
    crate::ffi_catch_or!(u64::MAX, {
        PROBE.with(|c| {
            let Ok(st) = c.try_borrow() else {
                return u64::MAX;
            };
            st.map.values().map(|e| e.used).min().unwrap_or(u64::MAX)
        })
    })
}

unsafe extern "C" fn probe_evict_one_cb(_ctx: *mut c_void) -> bool {
    crate::ffi_catch_or!(false, {
        PROBE.with(|c| {
            let Ok(mut st) = c.try_borrow_mut() else {
                return false;
            };
            let victim = st.map.iter().min_by_key(|(_, e)| e.used).map(|(&k, _)| k);
            if let Some(k) = victim {
                st.map.remove(&k);
                true
            } else {
                false
            }
        })
    })
}

unsafe extern "C" fn probe_evict_all_cb(_ctx: *mut c_void) {
    crate::ffi_catch_or!((), {
        PROBE.with(|c| {
            if let Ok(mut st) = c.try_borrow_mut() {
                st.map.clear();
            }
        });
    });
}

/// Called from PG syscache RELOID invalidation hook in `f2b_pg_hooks5.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_probe_cache_inval(hash: u32) {
    crate::ffi_catch_or!((), {
        PROBE.with(|c| {
            if let Ok(mut st) = c.try_borrow_mut() {
                st.map
                    .retain(|_, e| hash != 0 && e.rel_hash != hash && e.ix_hash != hash);
            }
        });
    });
}

/// Replaces `sift_f2s_probe_cache_get` (`src/col/f2/scope/probe_cache.c`).
///
/// # Safety
/// All pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_probe_cache_get(
    rel: *mut c_void,
    ix: *mut c_void,
    a_att: i16,
    b_att: i16,
    key: i64,
    snap: *const c_void,
    vals_out: *mut *const i64,
    n_out: *mut u32,
    pin_out: *mut *mut c_void,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks cache limit.
        if unsafe { sift_cache_limit_bytes() } == 0 {
            // SAFETY: `hit_out` is writable.
            unsafe { *hit_out = false };
            return Ok(());
        }
        let mut env = CProbeEnv::default();
        // SAFETY: pure relation/snapshot/xact field read.
        unsafe { sift_f2b_hook_probe_env(rel, ix, snap, &mut env) };
        if env.is_serializable {
            // SAFETY: `hit_out` is writable.
            unsafe { *hit_out = false };
            return Ok(());
        }
        let pk = ProbeKey {
            relid: env.relid,
            ix_oid: env.ix_oid,
            a_att,
            b_att,
            key,
        };
        let copy_vec: Option<Vec<i64>> = PROBE.with(|c| {
            let mut st = c.borrow_mut();
            let valid = st.map.get(&pk).is_some_and(|e| {
                e.rel_loc == env.rel_loc
                    && e.ix_loc == env.ix_loc
                    && {
                        // SAFETY: `snap` is valid.
                        unsafe { sift_snap_vis_equal(&raw const e.vis, snap) }
                    }
                    && e.curcid == env.curcid
                    && e.cmd_id == env.cmd_id
                    && e.nest_level == env.nest_level
                    && e.sub_xid == env.sub_xid
                    && e.top_xid == env.top_xid
            });
            if !valid {
                st.map.remove(&pk);
                return None;
            }
            st.clock += 1;
            let clk = st.clock;
            let ent = st.map.get_mut(&pk)?;
            ent.used = clk;
            Some(ent.members.clone())
        });
        let Some(members) = copy_vec else {
            // SAFETY: `hit_out` is writable.
            unsafe { *hit_out = false };
            return Ok(());
        };
        let buf = host_palloc(members.len().max(1) * size_of::<i64>(), false)?.cast::<i64>();
        if !members.is_empty() {
            // SAFETY: `buf` covers `members.len()` entries.
            unsafe { ptr::copy_nonoverlapping(members.as_ptr(), buf, members.len()) };
        }
        // SAFETY: output pointers are writable (`pin_out` is null since `buf` lives in caller mcxt).
        unsafe {
            *vals_out = buf;
            *n_out = members.len() as u32;
            *pin_out = ptr::null_mut();
            *hit_out = true;
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_probe_cache_put` (`src/col/f2/scope/probe_cache.c`).
///
/// # Safety
/// `rel`, `ix`, `snap`, and `vals` (`n` entries) must be valid.
pub(crate) unsafe fn sift_f2s_probe_cache_put(
    rel: *mut c_void,
    ix: *mut c_void,
    a_att: i16,
    b_att: i16,
    key: i64,
    snap: *const c_void,
    vals: *const i64,
    n: u32,
) {
    let mut env = CProbeEnv::default();
    // SAFETY: pure relation/snapshot/xact field read.
    unsafe { sift_f2b_hook_probe_env(rel, ix, snap, &mut env) };
    // SAFETY: pure budget queries.
    let limit = unsafe { sift_cache_limit_bytes() };
    let membytes = (n as usize).max(1) * size_of::<i64>();
    // SAFETY: `snap` is valid.
    let xidbytes = unsafe { sift_snap_vis_bytes(snap) };
    let bytes = size_of::<OverlayProbeEntry>() + membytes + xidbytes;
    // SAFETY: checks cache budget room.
    if !env.is_mvcc || limit == 0 || bytes > limit / 8 || !unsafe { sift_cache_room(bytes) } {
        return;
    }
    let members = if n == 0 || vals.is_null() {
        Vec::new()
    } else {
        // SAFETY: `vals` holds `n` entries.
        unsafe { slice::from_raw_parts(vals, n as usize).to_vec() }
    };
    let mut xids = vec![0u32; xidbytes / 4];
    let xptr = if xids.is_empty() {
        ptr::null_mut()
    } else {
        xids.as_mut_ptr()
    };
    // SAFETY: `xptr` has `xidbytes` writable bytes.
    let vis = unsafe { sift_snap_vis_copy(snap, xptr) };
    let pk = ProbeKey {
        relid: env.relid,
        ix_oid: env.ix_oid,
        a_att,
        b_att,
        key,
    };
    let need_register = PROBE.with(|c| {
        let mut st = c.borrow_mut();
        if !st.registered {
            st.registered = true;
            true
        } else {
            false
        }
    });
    if need_register {
        let kind = Box::leak(Box::new(CacheKind {
            name: c"scope_probe_members".as_ptr(),
            oldest: Some(probe_oldest_cb),
            evict_one: Some(probe_evict_one_cb),
            evict_all: Some(probe_evict_all_cb),
            counts: ptr::null_mut(),
            bytes: None,
            ctx: ptr::null_mut(),
        }));
        // SAFETY: registers `scope_probe_members` cache kind and syscache invalidator once
        // with `PROBE` unborrowed.
        unsafe {
            sift_cache_register(kind);
            sift_f2b_hook_probe_register_syscache();
        }
    }
    PROBE.with(|c| {
        let mut st = c.borrow_mut();
        if st.map.len() >= PROBE_CACHE_SLOTS {
            let victim = st.map.iter().min_by_key(|(_, e)| e.used).map(|(&k, _)| k);
            if let Some(k) = victim {
                st.map.remove(&k);
            }
        }
        st.clock += 1;
        let clk = st.clock;
        st.map.insert(
            pk,
            OverlayProbeEntry {
                rel_loc: env.rel_loc,
                ix_loc: env.ix_loc,
                rel_hash: env.rel_hash,
                ix_hash: env.ix_hash,
                vis,
                _xids: xids,
                curcid: env.curcid,
                cmd_id: env.cmd_id,
                nest_level: env.nest_level,
                sub_xid: env.sub_xid,
                top_xid: env.top_xid,
                members,
                used: clk,
            },
        );
    });
}
