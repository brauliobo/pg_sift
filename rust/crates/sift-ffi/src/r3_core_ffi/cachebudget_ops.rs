//! Rust cutover of `src/core/cachebudget.c` (context creation, adoption, retirement, resync, charge, delete, free, hash destroy).

use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::cachebudget::{
    CACHE, CContainerSlot, CEntrySlot, alloc_tracking_slot, cache_sync_container,
    detach_tracked_entry, free_container, free_tracking_slot, register_container,
    release_container_slot, resolve_resets, resync_entry, sift_r3_host_cache_create_child,
    sift_r3_host_cache_create_retired, sift_r3_host_cache_create_root, sift_r3_host_hash_destroy,
    sift_r3_host_mcxt_chunk_ctx, sift_r3_host_mcxt_delete, sift_r3_host_mcxt_firstchild,
    sift_r3_host_mcxt_nextchild, sift_r3_host_mcxt_parent, sift_r3_host_mcxt_register_cb,
    sift_r3_host_mcxt_set_parent, sift_r3_host_pfree, track_entry,
};
use super::memtrack::CMemContextCallback;
use crate::r3_f1_ws_ffi::scan::check_status;

/// Returns the reserved slot and, once no slot is live, the tracking slab with the empty blocks it keeps.
pub(crate) fn compact_tracking() {
    resolve_resets();
    let reserved = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.entry_by_cx.is_empty() {
            s.entry_by_cx.shrink_to_fit();
            s.active_entries.shrink_to_fit();
        }
        core::mem::replace(&mut s.reserved_entry, core::ptr::null_mut())
    });
    if !reserved.is_null() {
        free_tracking_slot(reserved.cast::<c_void>());
    }
    let idle_slab = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.live_slots > 0 {
            return core::ptr::null_mut();
        }
        s.track_header = 0;
        core::mem::replace(&mut s.track_cx, core::ptr::null_mut())
    });
    if !idle_slab.is_null() {
        // SAFETY: deletes `SiftCacheBudgetTrack`, which holds no live slot.
        unsafe { sift_r3_host_mcxt_delete(idle_slab) };
    }
}

pub(crate) fn root_context(err: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    resolve_resets();
    let cur = CACHE.with(|c| c.borrow().cache_root);
    if !cur.is_null() {
        return Ok(cur);
    }
    let mut root: *mut c_void = core::ptr::null_mut();
    // SAFETY: creates `SiftBackendCacheContext` inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_r3_host_cache_create_root(&mut root, err) })?;
    CACHE.with(|c| c.borrow_mut().cache_root = root);
    let _ = register_container(root, err)?;
    Ok(root)
}

/// Fallible Rust core of `sift_cache_root_context`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_root_context(
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match root_context(err) {
        Ok(cx) => {
            // SAFETY: `out_cx` is writable.
            unsafe { *out_cx = cx };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_cache_create_context`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_create_context(
    name: *const c_char,
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let root = match root_context(err) {
        Ok(r) => r,
        Err(st) => return st,
    };
    let root_slot = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let slot = &raw mut s.inline_containers[0];
        // SAFETY: `slot` is inline container 0.
        unsafe {
            if (*slot).cx == root && sift_r3_host_mcxt_firstchild(root) != (*slot).last_head {
                Some(slot)
            } else {
                None
            }
        }
    });
    if let Some(slot) = root_slot
        && let Err(st) = cache_sync_container(slot, err)
    {
        return st;
    }
    let mut cx: *mut c_void = core::ptr::null_mut();
    // SAFETY: creates child context under `root` inside `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_r3_host_cache_create_child(root, name, &mut cx, err) });
    if let Err(st) = register_container(cx, err) {
        return st;
    }
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let slot = &raw mut s.inline_containers[0];
        // SAFETY: updates `last_head` of root container.
        unsafe {
            if (*slot).cx == root && sift_r3_host_mcxt_firstchild(root) == cx {
                (*slot).last_head = cx;
            }
        }
    });
    // SAFETY: `out_cx` is writable.
    unsafe { *out_cx = cx };
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_cache_adopt_in`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_adopt_in(
    cx: *mut c_void,
    parent_in: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    resolve_resets();
    let parent = if !parent_in.is_null() {
        parent_in
    } else {
        match root_context(err) {
            Ok(r) => r,
            Err(st) => return st,
        }
    };

    let (self_c, self_te, old_ate, new_owner, new_ate, need_sync_new, need_reserve) =
        CACHE.with(|cell| {
            let s = cell.borrow();
            let self_c = s.find_container_raw(cx);
            let self_te = if self_c.is_null() {
                s.find_tracked_entry(cx)
            } else {
                core::ptr::null_mut()
            };
            // SAFETY: reads `cx->parent`.
            let cx_parent = unsafe { sift_r3_host_mcxt_parent(cx) };
            let old_ate = if self_c.is_null() && self_te.is_null() && !cx_parent.is_null() {
                s.ancestor_tracked_entry(cx_parent)
            } else {
                core::ptr::null_mut()
            };
            let new_owner = s.find_container_raw(parent);
            let new_ate = if new_owner.is_null() {
                s.ancestor_tracked_entry(parent)
            } else {
                core::ptr::null_mut()
            };
            // SAFETY: reads `new_owner->cx->firstchild`.
            let need_sync_new = !new_owner.is_null()
                && unsafe {
                    sift_r3_host_mcxt_firstchild((*new_owner).cx) != (*new_owner).last_head
                };
            let need_reserve = self_c.is_null()
                && self_te.is_null()
                && !new_owner.is_null()
                && s.reserved_entry.is_null();
            (
                self_c,
                self_te,
                old_ate,
                new_owner,
                new_ate,
                need_sync_new,
                need_reserve,
            )
        });

    if need_sync_new && let Err(st) = cache_sync_container(new_owner, err) {
        return st;
    }
    if need_reserve {
        match alloc_tracking_slot(err) {
            Ok(p) => CACHE.with(|c| c.borrow_mut().reserved_entry = p.cast::<CEntrySlot>()),
            Err(st) => return st,
        }
    }

    let mut free_c: *mut CContainerSlot = core::ptr::null_mut();
    let mut need_track_new = false;
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: adjusts `last_head` before `MemoryContextSetParent`.
        unsafe {
            if !self_te.is_null() {
                let own = (*self_te).owner;
                if !own.is_null() && !(*own).cx.is_null() && (*own).last_head == cx {
                    (*own).last_head = sift_r3_host_mcxt_nextchild(cx);
                }
            } else if !self_c.is_null() {
                let r0 = &raw mut s.inline_containers[0];
                if !(*r0).cx.is_null() && (*r0).last_head == cx {
                    (*r0).last_head = sift_r3_host_mcxt_nextchild(cx);
                }
            }
            sift_r3_host_mcxt_set_parent(cx, parent);
            if !self_c.is_null() && !s.in_budget(parent) {
                let active: Vec<*mut CEntrySlot> = s
                    .active_entries
                    .iter()
                    .map(|&a| a as *mut CEntrySlot)
                    .collect();
                for te in active {
                    if (*te).owner == self_c {
                        detach_tracked_entry(&mut s, te);
                    }
                }
                s.tracked_bytes = s.tracked_bytes.saturating_sub((*self_c).last_self);
                if release_container_slot(&mut s, self_c) {
                    free_c = self_c;
                }
            } else if !self_c.is_null() {
                if !new_owner.is_null() && sift_r3_host_mcxt_firstchild((*new_owner).cx) == cx {
                    (*new_owner).last_head = cx;
                }
            } else if !new_owner.is_null() {
                if !old_ate.is_null() {
                    let _ = resync_entry(&mut s, old_ate);
                }
                if !self_te.is_null() {
                    (*self_te).owner = new_owner;
                    let _ = resync_entry(&mut s, self_te);
                } else {
                    need_track_new = true;
                }
                if sift_r3_host_mcxt_firstchild((*new_owner).cx) == cx {
                    (*new_owner).last_head = cx;
                }
            } else {
                if !old_ate.is_null() {
                    let _ = resync_entry(&mut s, old_ate);
                }
                if !self_te.is_null() {
                    detach_tracked_entry(&mut s, self_te);
                }
                if !new_ate.is_null() {
                    let _ = resync_entry(&mut s, new_ate);
                }
            }
        }
    });

    if !free_c.is_null() {
        free_container(free_c);
    }
    if need_track_new && let Err(st) = track_entry(cx, new_owner, err) {
        return st;
    }
    CACHE.with(|c| c.borrow_mut().update_total());
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_cache_retire_context`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_retire_context(
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if cx.is_null() {
        return SiftStatus::Ok;
    }
    let mut retired = CACHE.with(|c| c.borrow().retired_root);
    if retired.is_null() {
        // SAFETY: creates `SiftCacheRetiredContext` inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_cache_create_retired(&mut retired, err) });
        CACHE.with(|c| c.borrow_mut().retired_root = retired);
    }
    // SAFETY: delegates to `sift_rs_r3_cache_adopt_in`.
    unsafe { sift_rs_r3_cache_adopt_in(cx, retired, err) }
}

/// Fallible Rust core of `sift_cache_resync_context`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_resync_context(
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if cx.is_null() {
        return SiftStatus::Ok;
    }
    resolve_resets();
    let container = CACHE.with(|cell| cell.borrow().find_container_raw(cx));
    if !container.is_null() {
        if let Err(st) = cache_sync_container(container, err) {
            return st;
        }
        CACHE.with(|c| c.borrow_mut().update_total());
        return SiftStatus::Ok;
    }
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let te = s.ancestor_tracked_entry(cx);
        if !te.is_null() {
            // SAFETY: `te` is valid.
            if !s.in_budget(unsafe { (*te).cx }) {
                detach_tracked_entry(&mut s, te);
            } else {
                let _ = resync_entry(&mut s, te);
            }
            s.update_total();
        }
    });
    SiftStatus::Ok
}

unsafe extern "C" fn uncharge_cb(_arg: *mut c_void) {
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        s.charged = core::ptr::null_mut();
        s.update_total();
    });
}

/// Replaces `sift_cache_charge` from `src/core/cachebudget.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_charge(cx: *mut c_void) {
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        debug_assert!(s.charged.is_null());
        s.charged = cx;
        s.charged_cb.func = Some(uncharge_cb);
        s.charged_cb.arg = core::ptr::null_mut();
        s.charged_cb.next = core::ptr::null_mut();
        let cb_ptr: *mut CMemContextCallback = &mut *s.charged_cb;
        // SAFETY: `charged_cb` is heap-boxed at a stable address.
        unsafe { sift_r3_host_mcxt_register_cb(cx, cb_ptr) };
    });
}

/// Replaces `sift_cache_delete_context` from `src/core/cachebudget.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_delete_context(cx: *mut c_void) {
    if cx.is_null() {
        return;
    }
    resolve_resets();
    let (was_evicting, prev_deleting, ate) = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let was_ev = s.evicting;
        let prev_del = s.deleting_cx;
        let c = s.find_container_raw(cx);
        let te = if c.is_null() {
            s.find_tracked_entry(cx)
        } else {
            core::ptr::null_mut()
        };
        // SAFETY: reads `cx->parent` and `cx->nextchild`.
        unsafe {
            let parent = sift_r3_host_mcxt_parent(cx);
            let ate = if s.in_budget(cx) && c.is_null() && te.is_null() {
                s.ancestor_tracked_entry(parent)
            } else {
                core::ptr::null_mut()
            };
            if !te.is_null() {
                let own = (*te).owner;
                if !own.is_null() && !(*own).cx.is_null() && (*own).last_head == cx {
                    (*own).last_head = if parent == (*own).cx {
                        sift_r3_host_mcxt_nextchild(cx)
                    } else {
                        core::ptr::null_mut()
                    };
                }
            } else if !c.is_null() && (*c).cx != s.cache_root {
                let pc = s.find_container_raw(parent);
                if !pc.is_null() && (*pc).last_head == cx {
                    (*pc).last_head = sift_r3_host_mcxt_nextchild(cx);
                }
            }
            if cx != s.cache_root && !parent.is_null() {
                sift_r3_host_mcxt_set_parent(cx, core::ptr::null_mut());
            }
            s.evicting = false;
            s.deleting_cx = cx;
            (was_ev, prev_del, ate)
        }
    });

    // SAFETY: deletes `cx` outside `CACHE` borrow so reset callbacks can safely re-enter.
    unsafe { sift_r3_host_mcxt_delete(cx) };

    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        s.deleting_cx = prev_deleting;
        s.evicting = was_evicting;
        // SAFETY: `ate` is checked for `!detached` and non-null `cx`.
        unsafe {
            if !ate.is_null() && !(*ate).detached && !(*ate).cx.is_null() {
                let _ = resync_entry(&mut s, ate);
            }
        }
        s.update_total();
    });
}

/// Fallible Rust core of `sift_cache_free`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_free(
    ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    resolve_resets();
    // SAFETY: `GetMemoryChunkContext` is infallible on valid `palloc`'d pointer.
    let cx = unsafe { sift_r3_host_mcxt_chunk_ctx(ptr) };
    let tracked = !cx.is_null() && CACHE.with(|c| c.borrow().in_budget(cx));
    // SAFETY: frees `ptr`.
    unsafe { sift_r3_host_pfree(ptr) };
    if tracked {
        // SAFETY: resyncs `cx`.
        return unsafe { sift_rs_r3_cache_resync_context(cx, err) };
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_cache_destroy_hash`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_destroy_hash(
    hash: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    resolve_resets();
    // SAFETY: gets chunk context and its parent before destroying hash.
    let (cx, survivor) = unsafe {
        let c = sift_r3_host_mcxt_chunk_ctx(hash);
        let p = sift_r3_host_mcxt_parent(c);
        (c, p)
    };
    let tracked = CACHE.with(|c| c.borrow().in_budget(cx));
    // SAFETY: destroys PG HTAB outside `CACHE` borrow.
    unsafe { sift_r3_host_hash_destroy(hash) };
    if tracked {
        // SAFETY: resyncs surviving parent context.
        return unsafe { sift_rs_r3_cache_resync_context(survivor, err) };
    }
    SiftStatus::Ok
}
