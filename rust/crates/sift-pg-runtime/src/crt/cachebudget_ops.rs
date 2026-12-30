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
use core::ffi::{c_char, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::host_result;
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
        free_tracking_slot(reserved.cast());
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
        unsafe { sift_r3_host_mcxt_delete(idle_slab) };
    }
}
pub(crate) fn root_context() -> Result<*mut HostMemCtx, SiftError> {
    resolve_resets();
    let cur = CACHE.with(|c| c.borrow().cache_root);
    if !cur.is_null() {
        return Ok(cur);
    }
    let root = unsafe { sift_r3_host_cache_create_root()? };
    CACHE.with(|c| c.borrow_mut().cache_root = root);
    let _ = register_container(root)?;
    Ok(root)
}
pub unsafe fn sift_rs_r3_cache_create_context(
    name: *const c_char,
    out_cx: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<*mut HostMemCtx, SiftError> = (|| unsafe {
        let root = root_context()?;
        let root_slot = CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let slot = &mut s.inline_containers[0];
            if slot.cx == root && sift_r3_host_mcxt_firstchild(root) != slot.last_head {
                Some(&raw mut *slot)
            } else {
                None
            }
        });
        if let Some(slot) = root_slot {
            cache_sync_container(slot)?;
        }
        let mut cx = core::ptr::null_mut();
        host_result!(sift_r3_host_cache_create_child(root, name, &mut cx))?;
        register_container(cx)?;
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let slot = &mut s.inline_containers[0];
            if slot.cx == root && sift_r3_host_mcxt_firstchild(root) == cx {
                slot.last_head = cx;
            }
        });
        Ok(cx)
    })();
    match res {
        Ok(cx) => {
            unsafe { *out_cx = cx };
            SiftStatus::Ok
        }
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub unsafe fn sift_rs_r3_cache_adopt_in(
    cx: *mut HostMemCtx,
    parent_in: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        resolve_resets();
        let parent = if !parent_in.is_null() {
            parent_in
        } else {
            match root_context() {
                Ok(r) => r,
                Err(e) => return write_error(err, &e),
            }
        };
        let (self_c, self_te, old_ate, new_owner, new_ate, need_sync_new, need_reserve) = CACHE
            .with(|cell| {
                let s = cell.borrow();
                let self_c = s.find_container_raw(cx);
                let self_te = if self_c.is_null() {
                    s.find_tracked_entry(cx)
                } else {
                    core::ptr::null_mut()
                };
                let cx_parent = sift_r3_host_mcxt_parent(cx);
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
                let need_sync_new = !new_owner.is_null() && {
                    let owner = &*new_owner;
                    sift_r3_host_mcxt_firstchild(owner.cx) != owner.last_head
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
        if need_sync_new && let Err(e) = cache_sync_container(new_owner) {
            return write_error(err, &e);
        }
        if need_reserve {
            match alloc_tracking_slot::<CEntrySlot>() {
                Ok(p) => CACHE.with(|c| c.borrow_mut().reserved_entry = p),
                Err(e) => return write_error(err, &e),
            }
        }
        let mut free_c: *mut CContainerSlot = core::ptr::null_mut();
        let mut need_track_new = false;
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            if !self_te.is_null() {
                let own = (&*self_te).owner;
                if !own.is_null() {
                    let own_ref = &mut *own;
                    if !own_ref.cx.is_null() && own_ref.last_head == cx {
                        own_ref.last_head = sift_r3_host_mcxt_nextchild(cx);
                    }
                }
            } else if !self_c.is_null() {
                let r0 = &mut s.inline_containers[0];
                if !r0.cx.is_null() && r0.last_head == cx {
                    r0.last_head = sift_r3_host_mcxt_nextchild(cx);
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
                    if (&*te).owner == self_c {
                        detach_tracked_entry(&mut s, te);
                    }
                }
                s.tracked_bytes = s.tracked_bytes.saturating_sub((&*self_c).last_self);
                if release_container_slot(&mut s, self_c) {
                    free_c = self_c;
                }
            } else if !self_c.is_null() {
                if !new_owner.is_null() {
                    let owner = &mut *new_owner;
                    if sift_r3_host_mcxt_firstchild(owner.cx) == cx {
                        owner.last_head = cx;
                    }
                }
            } else if !new_owner.is_null() {
                if !old_ate.is_null() {
                    let _ = resync_entry(&mut s, old_ate);
                }
                if !self_te.is_null() {
                    (&mut *self_te).owner = new_owner;
                    let _ = resync_entry(&mut s, self_te);
                } else {
                    need_track_new = true;
                }
                let owner = &mut *new_owner;
                if sift_r3_host_mcxt_firstchild(owner.cx) == cx {
                    owner.last_head = cx;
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
        });
        if !free_c.is_null() {
            free_container(free_c);
        }
        if need_track_new && let Err(e) = track_entry(cx, new_owner) {
            return write_error(err, &e);
        }
        CACHE.with(|c| c.borrow_mut().update_total());
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_cache_retire_context(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    unsafe {
        if cx.is_null() {
            return Ok(());
        }
        let mut retired = CACHE.with(|c| c.borrow().retired_root);
        if retired.is_null() {
            retired = sift_r3_host_cache_create_retired()?;
            CACHE.with(|c| c.borrow_mut().retired_root = retired);
        }
        host_result!(sift_rs_r3_cache_adopt_in(cx, retired))
    }
}
pub unsafe fn sift_rs_r3_cache_resync_context(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if cx.is_null() {
        return SiftStatus::Ok;
    }
    resolve_resets();
    let container = CACHE.with(|cell| cell.borrow().find_container_raw(cx));
    if !container.is_null() {
        if let Err(e) = cache_sync_container(container) {
            return unsafe { write_error(err, &e) };
        }
        CACHE.with(|c| c.borrow_mut().update_total());
        return SiftStatus::Ok;
    }
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let te = s.ancestor_tracked_entry(cx);
        if !te.is_null() {
            if !s.in_budget(unsafe { &*te }.cx) {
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
pub unsafe fn sift_cache_charge(cx: *mut HostMemCtx) {
    let cb_ptr: *mut CMemContextCallback = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        debug_assert!(s.charged.is_null());
        s.charged = cx;
        s.charged_cb.func = Some(uncharge_cb);
        s.charged_cb.arg = core::ptr::null_mut();
        s.charged_cb.next = core::ptr::null_mut();
        &raw mut *s.charged_cb
    });
    unsafe { sift_r3_host_mcxt_register_cb(cx, cb_ptr) };
}
pub unsafe extern "C" fn sift_cache_delete_context(cx: *mut HostMemCtx) {
    unsafe {
        if cx.is_null() {
            return;
        }
        resolve_resets();
        let (was_evicting, prev_deleting, ate) = CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let (was_ev, prev_del) = (s.evicting, s.deleting_cx);
            let c = s.find_container_raw(cx);
            let te = if c.is_null() {
                s.find_tracked_entry(cx)
            } else {
                core::ptr::null_mut()
            };
            {
                let parent = sift_r3_host_mcxt_parent(cx);
                let ate = if s.in_budget(cx) && c.is_null() && te.is_null() {
                    s.ancestor_tracked_entry(parent)
                } else {
                    core::ptr::null_mut()
                };
                if !te.is_null() {
                    let own = (&*te).owner;
                    if !own.is_null() {
                        let own_ref = &mut *own;
                        if !own_ref.cx.is_null() && own_ref.last_head == cx {
                            own_ref.last_head = if parent == own_ref.cx {
                                sift_r3_host_mcxt_nextchild(cx)
                            } else {
                                core::ptr::null_mut()
                            };
                        }
                    }
                } else if !c.is_null() && (&*c).cx != s.cache_root {
                    let pc = s.find_container_raw(parent);
                    if !pc.is_null() {
                        let pc_ref = &mut *pc;
                        if pc_ref.last_head == cx {
                            pc_ref.last_head = sift_r3_host_mcxt_nextchild(cx);
                        }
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
        sift_r3_host_mcxt_delete(cx);
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            s.deleting_cx = prev_deleting;
            s.evicting = was_evicting;
            if !ate.is_null() {
                let ate_ref = &*ate;
                if !ate_ref.detached && !ate_ref.cx.is_null() {
                    let _ = resync_entry(&mut s, ate);
                }
            }
            s.update_total();
        });
    }
}
pub(crate) unsafe fn sift_rs_r3_cache_free(ptr: *mut u8) -> Result<(), SiftError> {
    unsafe {
        resolve_resets();
        let cx = sift_r3_host_mcxt_chunk_ctx(ptr.cast());
        let tracked = !cx.is_null() && CACHE.with(|c| c.borrow().in_budget(cx));
        sift_r3_host_pfree(ptr.cast());
        if tracked {
            return host_result!(sift_rs_r3_cache_resync_context(cx));
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_r3_cache_destroy_hash(hash: *mut u8) -> Result<(), SiftError> {
    unsafe {
        resolve_resets();
        let (cx, survivor) = {
            let c = sift_r3_host_mcxt_chunk_ctx(hash.cast());
            let p = sift_r3_host_mcxt_parent(c);
            (c, p)
        };
        let tracked = CACHE.with(|c| c.borrow().in_budget(cx));
        sift_r3_host_hash_destroy(hash.cast());
        if tracked {
            return host_result!(sift_rs_r3_cache_resync_context(survivor));
        }
        Ok(())
    }
}
