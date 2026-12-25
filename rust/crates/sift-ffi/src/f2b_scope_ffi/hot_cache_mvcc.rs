//! MVCC DV-delta, L0-slab, and live-cube hot-cache pools (`src/col/f2/scope/hot_cache.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::CRelFileLocator;
use super::hot_cache_ffi::{
    CSiftDvDeltaKey, CSiftLiveCubeKey, CSiftSlabCacheKey, DvSlot, ExactSlot, HOT_SUB_SLOTS,
    HotHead, LiveCubeSlot, SlabSlot, build_hot_vis, ensure_hot_registered, hot_claim_adopted,
    hot_finish_commit, hot_hit, mvcc_matches, need_covers, settled_visible, sift_cache_adopt,
    sift_cache_delete_context, sift_cache_room, sift_f2b_hook_dv_delta_copy_in,
    sift_f2b_hook_dv_entry_nselected, sift_f2b_hook_live_cube_copy_in, sift_f2b_hook_scube_copy,
    sift_f2b_hook_slab_entry_copy_in, slot_live, sub_drop, with_hot,
};
use super::misc_utils::{sift_scope_xs, xs_on};
use crate::ffi_guard;
use crate::flip7_core_root::cache_slot::{
    SiftCachePin, SiftCacheSlot, SiftPinCache, sift_pin_cache_drop_if,
};

#[inline]
fn dv_key_base_eq(a: &CSiftDvDeltaKey, b: &CSiftDvDeltaKey) -> bool {
    a.locator == b.locator
        && a.part_gen == b.part_gen
        && a.dv_gen == b.dv_gen
        && a.summary == b.summary
        && a.ord == b.ord
        && a.meta_gen == b.meta_gen
        && a.excl_key == b.excl_key
}

#[inline]
fn dv_stamp_eq(a: &CSiftDvDeltaKey, b: &CSiftDvDeltaKey) -> bool {
    a.dv_lsn == b.dv_lsn && a.dv_count == b.dv_count && a.dv_pages == b.dv_pages
}

unsafe extern "C" fn dv_same(s: *const SiftCacheSlot, key: *const c_void) -> bool {
    // SAFETY: `s` and `key` are `DvSlot` pointers.
    let (e, v) = unsafe { (&*(s.cast::<DvSlot>()), &*(key.cast::<DvSlot>())) };
    dv_key_base_eq(&e.key, &v.key)
        && ((dv_stamp_eq(&e.key, &v.key) && (!e.mv.settled || v.mv.settled))
            || (e.mv.settled
                && v.mv.settled
                && e.key.dv_pages < v.key.dv_pages
                && need_covers(&v.key.need, &e.key.need)))
}

/// Replaces `sift_scope_dv_delta_get` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `key`, `snap`, and `exact` must be valid; `pin` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dv_delta_get(
    key_ptr: *const CSiftDvDeltaKey,
    snap: *const c_void,
    snap_xmin: u64,
    pin: *mut *mut SiftCachePin,
    exact: *mut bool,
) -> *const c_void {
    // SAFETY: `key_ptr` is valid.
    let key = unsafe { &*key_ptr };
    with_hot(|st| {
        let mut pick: *mut DvSlot = ptr::null_mut();
        let mut prefix: *mut DvSlot = ptr::null_mut();
        for e in st.dv_slots.iter_mut() {
            if !slot_live(&e.h.slot)
                || !dv_key_base_eq(&e.key, key)
                || !need_covers(&e.key.need, &key.need)
            {
                continue;
            }
            // SAFETY: `mvcc_matches` checks snapshot equality.
            if dv_stamp_eq(&e.key, key) && {
                // SAFETY: `snap` is valid.
                unsafe { mvcc_matches(&e.mv, snap, snap_xmin) }
            } {
                pick = e as *mut DvSlot;
                break;
            }
            let nsel = if e.val.is_null() {
                0
            } else {
                // SAFETY: `e.val` is non-null.
                unsafe { sift_f2b_hook_dv_entry_nselected(e.val) }
            };
            if nsel > 0
                && e.key.dv_pages < key.dv_pages
                && settled_visible(&e.mv, snap_xmin)
                && (prefix.is_null() || {
                    // SAFETY: `prefix` is non-null.
                    unsafe { (*prefix).key.dv_pages }
                } < e.key.dv_pages)
            {
                prefix = e as *mut DvSlot;
            }
        }
        let chosen = if !pick.is_null() { pick } else { prefix };
        let pool = &raw mut *st.dv_cache;
        let h = if chosen.is_null() {
            ptr::null_mut()
        } else {
            // SAFETY: `chosen` is non-null.
            unsafe { &raw mut (*chosen).h }
        };
        let v = if hot_hit(st, pool, h, pin) {
            // SAFETY: `chosen` is non-null.
            unsafe { (*chosen).val }
        } else {
            ptr::null()
        };
        let is_exact = !v.is_null() && {
            // SAFETY: `chosen` is non-null when `v` is non-null.
            dv_stamp_eq(unsafe { &(*chosen).key }, key)
        };
        // SAFETY: `exact` is writable and updates optional EXPLAIN counter.
        unsafe {
            *exact = is_exact;
            if xs_on() {
                let xs = sift_scope_xs.as_ptr();
                if is_exact {
                    (*xs).dv_delta.hit += 1;
                } else {
                    (*xs).dv_delta.miss += 1;
                }
            }
        }
        v
    })
}

/// Replaces `sift_scope_dv_delta_put` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// All pointers must be valid.
fn copy_in_with_vis(
    copy_fn: CopyInFn,
    val: *const c_void,
    snap: *const c_void,
    settled: bool,
    settled_after: u64,
) -> Result<
    Option<(*mut HostMemCtx, *mut c_void, super::hot_cache_ffi::HotVis)>,
    sift_host::SiftError,
> {
    let (mut cx, mut copy, mut ok) = (ptr::null_mut(), ptr::null_mut(), false);
    super::call_eb(|eb| {
        // SAFETY: checks room + creates context + copies payload inside `SIFT_HOST_TRY`.
        unsafe { copy_fn(val, &mut cx, &mut copy, &mut ok, eb) }
    })?;
    if !ok {
        return Ok(None);
    }
    let mv = match build_hot_vis(cx, snap, settled, settled_after) {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: frees `cx` on OOM.
            unsafe { sift_cache_delete_context(cx) };
            return Err(e);
        }
    };
    Ok(Some((cx, copy, mv)))
}

type CopyInFn = unsafe fn(
    *const c_void,
    *mut *mut HostMemCtx,
    *mut *mut c_void,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;

trait MvccPutSlot: Sized {
    type Key: Copy;
    const COPY_IN: CopyInFn;
    const SAME: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool;
    fn pool_of(st: &mut super::hot_cache_ffi::HotState) -> *mut SiftPinCache;
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool);
    fn head_ptr(p: *mut Self) -> *mut super::hot_cache_ffi::HotHead;
    fn fill(&mut self, key: Self::Key, mv: super::hot_cache_ffi::HotVis, val: *mut c_void);
    fn with_probe<R>(
        key: &Self::Key,
        mv: super::hot_cache_ffi::HotVis,
        f: impl FnOnce(*const c_void) -> R,
    ) -> R {
        let _ = mv;
        f((key as *const Self::Key).cast())
    }
}

impl MvccPutSlot for DvSlot {
    type Key = CSiftDvDeltaKey;
    const COPY_IN: CopyInFn = sift_f2b_hook_dv_delta_copy_in;
    const SAME: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool = dv_same;
    fn pool_of(st: &mut super::hot_cache_ffi::HotState) -> *mut SiftPinCache {
        &raw mut *st.dv_cache
    }
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool) {
        (k.locator, k.relhash, k.has_relhash)
    }
    fn head_ptr(p: *mut Self) -> *mut super::hot_cache_ffi::HotHead {
        // SAFETY: `p` is non-null.
        unsafe { &raw mut (*p).h }
    }
    fn fill(&mut self, key: Self::Key, mv: super::hot_cache_ffi::HotVis, val: *mut c_void) {
        self.mv = mv;
        self.key = key;
        self.val = val;
    }
    fn with_probe<R>(
        key: &Self::Key,
        mv: super::hot_cache_ffi::HotVis,
        f: impl FnOnce(*const c_void) -> R,
    ) -> R {
        // SAFETY: zero-initialized probe key.
        let mut claim: DvSlot = unsafe { core::mem::zeroed() };
        claim.key = *key;
        claim.mv = mv;
        f((&raw const claim).cast())
    }
}

impl MvccPutSlot for SlabSlot {
    type Key = CSiftSlabCacheKey;
    const COPY_IN: CopyInFn = sift_f2b_hook_slab_entry_copy_in;
    const SAME: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool = slab_same;
    fn pool_of(st: &mut super::hot_cache_ffi::HotState) -> *mut SiftPinCache {
        &raw mut *st.slab_cache
    }
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool) {
        (k.locator, k.relhash, k.has_relhash)
    }
    fn head_ptr(p: *mut Self) -> *mut super::hot_cache_ffi::HotHead {
        // SAFETY: `p` is non-null.
        unsafe { &raw mut (*p).h }
    }
    fn fill(&mut self, key: Self::Key, mv: super::hot_cache_ffi::HotVis, val: *mut c_void) {
        self.mv = mv;
        self.key = key;
        self.val = val;
    }
}

impl MvccPutSlot for LiveCubeSlot {
    type Key = CSiftLiveCubeKey;
    const COPY_IN: CopyInFn = sift_f2b_hook_live_cube_copy_in;
    const SAME: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool = live_same;
    fn pool_of(st: &mut super::hot_cache_ffi::HotState) -> *mut SiftPinCache {
        &raw mut *st.live_cache
    }
    fn key_meta(k: &Self::Key) -> (CRelFileLocator, u32, bool) {
        (k.locator, k.relhash, k.has_relhash)
    }
    fn head_ptr(p: *mut Self) -> *mut super::hot_cache_ffi::HotHead {
        // SAFETY: `p` is non-null.
        unsafe { &raw mut (*p).h }
    }
    fn fill(&mut self, key: Self::Key, mv: super::hot_cache_ffi::HotVis, val: *mut c_void) {
        self.mv = mv;
        self.key = key;
        self.cube = val;
    }
}

fn put_mvcc_slot<T: MvccPutSlot>(
    key: T::Key,
    snap: *const c_void,
    settled: bool,
    settled_after: u64,
    val: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let Some((cx, copy, mv)) = copy_in_with_vis(T::COPY_IN, val, snap, settled, settled_after)?
        else {
            return Ok(());
        };
        let (loc, rh, hrh) = T::key_meta(&key);
        ensure_hot_registered();
        if !cx.is_null() {
            // SAFETY: adopts `cx` into cache hierarchy with `HOT` unborrowed.
            unsafe { sift_cache_adopt(cx) };
        }
        let claimed = T::with_probe(&key, mv, |probe| {
            with_hot(|st| {
                let pool = T::pool_of(st);
                let e = hot_claim_adopted(pool, T::SAME, probe, cx).cast::<T>();
                if e.is_null() {
                    return None;
                }
                // SAFETY: `e` is a valid claimed slot of type `T`.
                unsafe {
                    (*e).fill(key, mv, copy);
                    let h = T::head_ptr(e);
                    (*h).locator = loc;
                    (*h).relhash = rh;
                    (*h).has_relhash = hrh;
                    Some((pool, h, (*h).slot.used))
                }
            })
        });
        match claimed {
            Some((pool, h, used)) => hot_finish_commit(pool, h, cx, used),
            None => {
                if !cx.is_null() {
                    // SAFETY: deletes unowned `cx` when all slots are pinned.
                    unsafe { sift_cache_delete_context(cx) };
                }
            }
        }
        Ok(())
    })
}

fn finish_mvcc_hit<T: MvccPutSlot>(
    st: &mut super::hot_cache_ffi::HotState,
    pool: *mut SiftPinCache,
    hit: *mut T,
    stat_hit: *mut u64,
    stat_miss: *mut u64,
    pin: *mut *mut SiftCachePin,
) -> bool {
    if xs_on() {
        // SAFETY: updates optional single-threaded PG backend EXPLAIN counter.
        unsafe {
            if !hit.is_null() {
                *stat_hit += 1;
            } else {
                *stat_miss += 1;
            }
        }
    }
    let h = if hit.is_null() {
        ptr::null_mut()
    } else {
        T::head_ptr(hit)
    };
    hot_hit(st, pool, h, pin)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_rs_f2b_dv_delta_put(
    key_ptr: *const CSiftDvDeltaKey,
    snap: *const c_void,
    settled: bool,
    settled_after: u64,
    val: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `key_ptr` is valid.
    put_mvcc_slot::<DvSlot>(unsafe { *key_ptr }, snap, settled, settled_after, val, err)
}

fn slab_key_eq(a: &CSiftSlabCacheKey, b: &CSiftSlabCacheKey) -> bool {
    a.locator == b.locator
        && a.part_id == b.part_id
        && a.slab_blk == b.slab_blk
        && a.slab_lsn == b.slab_lsn
        && a.slab_count == b.slab_count
        && a.slab_pages == b.slab_pages
        && a.pend_del_blk == b.pend_del_blk
        && a.pd_lsn == b.pd_lsn
        && a.pd_count == b.pd_count
        && a.pd_pages == b.pd_pages
        && a.summary == b.summary
        && a.ord == b.ord
        && a.meta_gen == b.meta_gen
        && a.excl_leaf == b.excl_leaf
        && a.part_gen == b.part_gen
        && a.dv_gen == b.dv_gen
        && a.dv_lsn == b.dv_lsn
        && a.dv_count == b.dv_count
        && a.dv_pages == b.dv_pages
        && a.keyed == b.keyed
        && (!a.keyed || a.scope_key == b.scope_key)
        && need_covers(&a.need, &b.need)
        && need_covers(&b.need, &a.need)
}

unsafe extern "C" fn slab_same(s: *const SiftCacheSlot, key: *const c_void) -> bool {
    // SAFETY: `s` is `SlabSlot *` and `key` is `CSiftSlabCacheKey *`.
    unsafe {
        slab_key_eq(
            &(*(s.cast::<SlabSlot>())).key,
            &*(key.cast::<CSiftSlabCacheKey>()),
        )
    }
}

/// Replaces `sift_scope_slab_cache_get` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `key_ptr` and `snap` must be valid; `pin` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_slab_cache_get(
    key_ptr: *const CSiftSlabCacheKey,
    snap: *const c_void,
    snap_xmin: u64,
    pin: *mut *mut SiftCachePin,
) -> *const c_void {
    // SAFETY: `key_ptr` is valid.
    let key = unsafe { &*key_ptr };
    with_hot(|st| {
        let mut hit: *mut SlabSlot = ptr::null_mut();
        for e in st.slab_slots.iter_mut() {
            if slot_live(&e.h.slot) && slab_key_eq(&e.key, key) && {
                // SAFETY: `snap` is valid.
                unsafe { mvcc_matches(&e.mv, snap, snap_xmin) }
            } {
                hit = e as *mut SlabSlot;
                break;
            }
        }
        let pool = &raw mut *st.slab_cache;
        let xs = sift_scope_xs.as_ptr();
        // SAFETY: raw pointers to single-threaded PG backend stats struct.
        let (sh, sm) = unsafe { (&raw mut (*xs).slab.hit, &raw mut (*xs).slab.miss) };
        if finish_mvcc_hit(st, pool, hit, sh, sm, pin) {
            // SAFETY: `hit` is non-null.
            unsafe { (*hit).val }
        } else {
            ptr::null()
        }
    })
}

/// Replaces `sift_scope_slab_cache_put` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_slab_cache_put(
    key_ptr: *const CSiftSlabCacheKey,
    snap: *const c_void,
    settled: bool,
    settled_after: u64,
    val: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `key_ptr` is valid.
    put_mvcc_slot::<SlabSlot>(unsafe { *key_ptr }, snap, settled, settled_after, val, err)
}

fn live_key_base_eq(a: &CSiftLiveCubeKey, b: &CSiftLiveCubeKey) -> bool {
    a.locator == b.locator
        && a.summary == b.summary
        && a.meta_gen == b.meta_gen
        && a.dv_sig == b.dv_sig
        && a.ord == b.ord
        && a.excl_leaf == b.excl_leaf
        && a.unfiltered_excl == b.unfiltered_excl
        && a.distinct == b.distinct
        && a.scope_key == b.scope_key
        && a.month_id == b.month_id
}

unsafe extern "C" fn live_same(s: *const SiftCacheSlot, key: *const c_void) -> bool {
    // SAFETY: `s` is `LiveCubeSlot *` and `key` is `CSiftLiveCubeKey *`.
    unsafe {
        live_key_base_eq(
            &(*(s.cast::<LiveCubeSlot>())).key,
            &*(key.cast::<CSiftLiveCubeKey>()),
        )
    }
}

/// Replaces `sift_scope_live_cube_get` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_live_cube_get(
    key_ptr: *const CSiftLiveCubeKey,
    snap: *const c_void,
    snap_xmin: u64,
    out: *mut c_void,
    is_empty: *mut bool,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `key_ptr` is valid.
        let key = unsafe { &*key_ptr };
        let cube_opt: Option<*mut c_void> = with_hot(|st| {
            let hit = st
                .live_slots
                .iter_mut()
                .find(|e| {
                    slot_live(&e.h.slot)
                        && live_key_base_eq(&e.key, key)
                        && need_covers(&e.key.need, &key.need)
                        && {
                            // SAFETY: `snap` is valid.
                            unsafe { mvcc_matches(&e.mv, snap, snap_xmin) }
                        }
                })
                .map_or(ptr::null_mut(), |e| e as *mut LiveCubeSlot);
            let pool = &raw mut *st.live_cache;
            let xs = sift_scope_xs.as_ptr();
            // SAFETY: raw pointers to single-threaded PG backend stats struct.
            let (lh, lm) = unsafe { (&raw mut (*xs).live_cube.hit, &raw mut (*xs).live_cube.miss) };
            if !finish_mvcc_hit(st, pool, hit, lh, lm, ptr::null_mut()) {
                return None;
            }
            // SAFETY: `hit` is non-null.
            Some(unsafe { (*hit).cube })
        });
        let Some(cube) = cube_opt else {
            // SAFETY: `found_out` is writable.
            unsafe { *found_out = false };
            return Ok(());
        };
        // SAFETY: `is_empty` is writable.
        unsafe { *is_empty = cube.is_null() };
        if !cube.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded `sift_scube_copy`.
                unsafe { sift_f2b_hook_scube_copy(out, cube, eb) }
            })?;
        }
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = true };
        Ok(())
    })
}

/// Replaces `sift_scope_live_cube_put` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_live_cube_put(
    key_ptr: *const CSiftLiveCubeKey,
    snap: *const c_void,
    settled: bool,
    settled_after: u64,
    cube: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `key_ptr` is valid.
    put_mvcc_slot::<LiveCubeSlot>(unsafe { *key_ptr }, snap, settled, settled_after, cube, err)
}

unsafe extern "C" fn head_of_rel(s: *const SiftCacheSlot, locator: *const c_void) -> bool {
    // SAFETY: `s` is `HotHead *` and `locator` is `CRelFileLocator *`.
    unsafe { (*(s.cast::<HotHead>())).locator == *(locator.cast::<CRelFileLocator>()) }
}

/// Replaces `sift_scope_hot_cache_forget` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `locator` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_hot_cache_forget(locator: *const CRelFileLocator) {
    // SAFETY: `locator` is valid.
    let loc = unsafe { *locator };
    with_hot(|st| {
        for i in 0..HOT_SUB_SLOTS {
            if st.sub_slots[i].in_use && st.sub_slots[i].key.locator == loc {
                sub_drop(st, i as i16);
            }
        }
        for pool in st.pools_mut() {
            // SAFETY: `pool` is valid.
            unsafe { sift_pin_cache_drop_if(pool, head_of_rel, (&raw const loc).cast()) };
        }
    });
}

unsafe extern "C" fn exact_same(s: *const SiftCacheSlot, key: *const c_void) -> bool {
    // SAFETY: `s` and `key` are `ExactSlot` pointers.
    let (e, k) = unsafe { (&*(s.cast::<ExactSlot>()), &*(key.cast::<ExactSlot>())) };
    e.h.locator == k.h.locator && e.part_gen == k.part_gen
}

/// Replaces `sift_scope_exact_cache_get` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `locator` and `mask` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_exact_cache_get(
    locator: *const CRelFileLocator,
    part_gen: u64,
    mask: *mut u64,
) -> bool {
    // SAFETY: `locator` is valid.
    let loc = unsafe { *locator };
    with_hot(|st| {
        let mut found: *mut ExactSlot = ptr::null_mut();
        for slot in st.exact_slots.iter_mut() {
            if slot_live(&slot.h.slot) && slot.h.locator == loc && slot.part_gen == part_gen {
                found = slot as *mut ExactSlot;
                break;
            }
        }
        let pool = &raw mut *st.exact_cache;
        let h = if found.is_null() {
            ptr::null_mut()
        } else {
            // SAFETY: `found` is non-null.
            unsafe { &raw mut (*found).h }
        };
        if !hot_hit(st, pool, h, ptr::null_mut()) {
            return false;
        }
        // SAFETY: `mask` and `found` are valid.
        unsafe { *mask = (*found).exact_mask };
        true
    })
}

/// Replaces `sift_scope_exact_cache_put` (`src/col/f2/scope/hot_cache.c`).
///
/// # Safety
/// `locator` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_exact_cache_put(
    locator: *const CRelFileLocator,
    part_gen: u64,
    mask: u64,
) {
    // SAFETY: checks cache budget room with `HOT` unborrowed.
    if !unsafe { sift_cache_room(size_of::<ExactSlot>()) } {
        return;
    }
    // SAFETY: `locator` is valid.
    let loc = unsafe { *locator };
    ensure_hot_registered();
    let claimed = with_hot(|st| {
        // SAFETY: zero-initialized probe key.
        let mut k: ExactSlot = unsafe { core::mem::zeroed() };
        k.h.locator = loc;
        k.part_gen = part_gen;
        let pool = &raw mut *st.exact_cache;
        let e = hot_claim_adopted(pool, exact_same, (&raw const k).cast(), ptr::null_mut())
            .cast::<ExactSlot>();
        if e.is_null() {
            return None;
        }
        // SAFETY: `e` is a valid claimed slot.
        unsafe {
            (*e).part_gen = part_gen;
            (*e).exact_mask = mask;
            (*e).h.locator = loc;
            (*e).h.relhash = 0;
            (*e).h.has_relhash = false;
            Some((pool, &raw mut (*e).h, (*e).h.slot.used))
        }
    });
    if let Some((pool, h, used)) = claimed {
        hot_finish_commit(pool, h, ptr::null_mut(), used);
    }
}
