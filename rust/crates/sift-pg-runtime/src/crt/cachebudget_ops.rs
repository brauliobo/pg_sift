use super::cachebudget::{
    CACHE, ContainerRef, CtxPtr, EntryRef, alloc_entry_slot, cache_sync_container, context_parent,
    detach_tracked_entry, first_child, free_container, free_entry_slot, next_child, register_container,
    release_container_slot, resolve_resets, resync_entry, set_parent, sift_r3_host_cache_create_child,
    sift_r3_host_cache_create_retired, sift_r3_host_cache_create_root, sift_r3_host_mcxt_chunk_ctx, track_entry,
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
        s.reserved_entry.take()
    });
    if let Some(reserved) = reserved {
        free_entry_slot(reserved);
    }
    let idle_slab = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.live_slots > 0 {
            return None;
        }
        s.track_header = 0;
        s.track_cx.take()
    });
    if let Some(idle_slab) = idle_slab {
        // SAFETY: no tracking slots remain live in `idle_slab`.
        unsafe { crate::crt::host::pg_syms::MemoryContextDelete(idle_slab.as_ptr()) };
    }
}

pub(crate) fn root_context() -> Result<CtxPtr, SiftError> {
    resolve_resets();
    if let Some(cur) = CACHE.with(|c| c.borrow().cache_root) {
        return Ok(cur);
    }
    let root = sift_r3_host_cache_create_root()?;
    let root_ptr = CtxPtr::new(root).ok_or_else(|| SiftError::invariant("cache root context was null"))?;
    CACHE.with(|c| c.borrow_mut().cache_root = Some(root_ptr));
    // SAFETY: `root_ptr` was just created by `sift_r3_host_cache_create_root`.
    let _ = register_container(unsafe { root_ptr.as_ref() })?;
    Ok(root_ptr)
}

pub unsafe fn sift_rs_r3_cache_create_context(
    name: *const c_char,
    out_cx: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<*mut HostMemCtx, SiftError> = (|| unsafe {
        let root_ptr = root_context()?;
        let root = root_ptr.as_ref();
        let root_slot = CACHE.with(|cell| {
            let s = cell.borrow();
            let slot = &s.inline_containers[0];
            if slot.cx == Some(root_ptr) && first_child(root).map(CtxPtr::from_ref) != slot.last_head {
                Some(s.root_slot_ref())
            } else {
                None
            }
        });
        if let Some(slot) = root_slot {
            cache_sync_container(slot)?;
        }
        let mut cx = core::ptr::null_mut();
        host_result!(sift_r3_host_cache_create_child(root.as_ptr(), name, &mut cx))?;
        let cx_ptr = CtxPtr::new(cx).ok_or_else(|| SiftError::invariant("cache child context was null"))?;
        register_container(cx_ptr.as_ref())?;
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let slot = &mut s.inline_containers[0];
            if slot.cx == Some(root_ptr) && first_child(root).map(CtxPtr::from_ref) == Some(cx_ptr) {
                slot.last_head = Some(cx_ptr);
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
        let Some(cx_ptr) = CtxPtr::new(cx) else {
            return SiftStatus::Ok;
        };
        let parent = if let Some(p) = CtxPtr::new(parent_in) {
            p
        } else {
            match root_context() {
                Ok(r) => r,
                Err(e) => return write_error(err, &e),
            }
        };
        let (self_c, self_te, old_ate, new_owner, new_ate, need_sync_new, need_reserve) = CACHE.with(|cell| {
            let s = cell.borrow();
            let self_c = s.find_container(cx_ptr);
            let self_te = if self_c.is_none() { s.find_tracked_entry(cx_ptr) } else { None };
            let cx_parent = context_parent(cx_ptr.as_ref());
            let old_ate =
                if self_c.is_none() && self_te.is_none() { s.ancestor_tracked_entry(cx_parent) } else { None };
            let new_owner = s.find_container(parent);
            let new_ate = if new_owner.is_none() { s.ancestor_tracked_entry(Some(parent.as_ref())) } else { None };
            let need_sync_new = new_owner.is_some_and(|no| {
                let owner = s.container(no);
                owner.cx.is_some_and(|ocx| first_child(ocx.as_ref()).map(CtxPtr::from_ref) != owner.last_head)
            });
            let need_reserve =
                self_c.is_none() && self_te.is_none() && new_owner.is_some() && s.reserved_entry.is_none();
            (self_c, self_te, old_ate, new_owner, new_ate, need_sync_new, need_reserve)
        });
        if need_sync_new
            && let Some(new_owner) = new_owner
            && let Err(e) = cache_sync_container(new_owner)
        {
            return write_error(err, &e);
        }
        if need_reserve {
            match alloc_entry_slot() {
                Ok(p) => CACHE.with(|c| c.borrow_mut().reserved_entry = Some(p)),
                Err(e) => return write_error(err, &e),
            }
        }
        let mut free_c: Option<ContainerRef> = None;
        let mut need_track_new = false;
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            if let Some(self_te) = self_te {
                if let Some(own) = s.entry(self_te).owner {
                    let own_ref = s.container_mut(own);
                    if own_ref.cx.is_some() && own_ref.last_head == Some(cx_ptr) {
                        own_ref.last_head = next_child(cx_ptr.as_ref()).map(CtxPtr::from_ref);
                    }
                }
            } else if self_c.is_some() {
                let r0 = &mut s.inline_containers[0];
                if r0.cx.is_some() && r0.last_head == Some(cx_ptr) {
                    r0.last_head = next_child(cx_ptr.as_ref()).map(CtxPtr::from_ref);
                }
            }
            set_parent(cx_ptr.as_ref(), Some(parent.as_ref()));
            if let Some(self_c) = self_c {
                if !s.in_budget(Some(parent.as_ref())) {
                    let active: Vec<EntryRef> = s.active_entries.iter().copied().collect();
                    for te in active {
                        if s.entry(te).owner == Some(self_c) {
                            detach_tracked_entry(&mut s, te);
                        }
                    }
                    let last_self = s.container(self_c).last_self;
                    s.tracked_bytes = s.tracked_bytes.saturating_sub(last_self);
                    if release_container_slot(&mut s, self_c) {
                        free_c = Some(self_c);
                    }
                } else if let Some(new_owner) = new_owner {
                    let owner = s.container_mut(new_owner);
                    if owner.cx.is_some_and(|ocx| first_child(ocx.as_ref()).map(CtxPtr::from_ref) == Some(cx_ptr)) {
                        owner.last_head = Some(cx_ptr);
                    }
                }
            } else if let Some(new_owner) = new_owner {
                if let Some(old_ate) = old_ate {
                    let _ = resync_entry(&mut s, old_ate);
                }
                if let Some(self_te) = self_te {
                    s.entry_mut(self_te).owner = Some(new_owner);
                    let _ = resync_entry(&mut s, self_te);
                } else {
                    need_track_new = true;
                }
                let owner = s.container_mut(new_owner);
                if owner.cx.is_some_and(|ocx| first_child(ocx.as_ref()).map(CtxPtr::from_ref) == Some(cx_ptr)) {
                    owner.last_head = Some(cx_ptr);
                }
            } else {
                if let Some(old_ate) = old_ate {
                    let _ = resync_entry(&mut s, old_ate);
                }
                if let Some(self_te) = self_te {
                    detach_tracked_entry(&mut s, self_te);
                }
                if let Some(new_ate) = new_ate {
                    let _ = resync_entry(&mut s, new_ate);
                }
            }
        });
        if let Some(free_c) = free_c {
            free_container(free_c);
        }
        if need_track_new
            && let Some(new_owner) = new_owner
            && let Err(e) = track_entry(cx_ptr.as_ref(), new_owner)
        {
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
        let retired = match CACHE.with(|c| c.borrow().retired_root) {
            Some(r) => r,
            None => {
                let raw = sift_r3_host_cache_create_retired()?;
                let r = CtxPtr::new(raw).ok_or_else(|| SiftError::invariant("retired cache root was null"))?;
                CACHE.with(|c| c.borrow_mut().retired_root = Some(r));
                r
            }
        };
        host_result!(sift_rs_r3_cache_adopt_in(cx, retired.as_ptr()))
    }
}

pub unsafe fn sift_rs_r3_cache_resync_context(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus {
    let Some(cx_ptr) = CtxPtr::new(cx) else {
        return SiftStatus::Ok;
    };
    resolve_resets();
    if let Some(container) = CACHE.with(|cell| cell.borrow().find_container(cx_ptr)) {
        if let Err(e) = cache_sync_container(container) {
            return unsafe { write_error(err, &e) };
        }
        CACHE.with(|c| c.borrow_mut().update_total());
        return SiftStatus::Ok;
    }
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if let Some(te) = s.ancestor_tracked_entry(Some(unsafe { cx_ptr.as_ref() })) {
            let in_budget = s.entry(te).cx.is_some_and(|p| s.in_budget(Some(unsafe { p.as_ref() })));
            if !in_budget {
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
        s.charged = None;
        s.update_total();
    });
}

pub unsafe fn sift_cache_charge(cx: *mut HostMemCtx) {
    let Some(cx_ptr) = CtxPtr::new(cx) else {
        return;
    };
    let cb_ptr: *mut CMemContextCallback = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        debug_assert!(s.charged.is_none());
        s.charged = Some(cx_ptr);
        s.charged_cb.func = Some(uncharge_cb);
        s.charged_cb.arg = core::ptr::null_mut();
        s.charged_cb.next = core::ptr::null_mut();
        &raw mut *s.charged_cb
    });
    unsafe { crate::crt::host::pg_syms::MemoryContextRegisterResetCallback(cx, cb_ptr.cast()) };
}

pub unsafe extern "C" fn sift_cache_delete_context(cx: *mut HostMemCtx) {
    unsafe {
        let Some(cx_ptr) = CtxPtr::new(cx) else {
            return;
        };
        resolve_resets();
        let (was_evicting, prev_deleting, ate) = CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let (was_ev, prev_del) = (s.evicting, s.deleting_cx);
            let c = s.find_container(cx_ptr);
            let te = if c.is_none() { s.find_tracked_entry(cx_ptr) } else { None };
            let parent = context_parent(cx_ptr.as_ref()).map(CtxPtr::from_ref);
            let ate = if s.in_budget(Some(cx_ptr.as_ref())) && c.is_none() && te.is_none() {
                s.ancestor_tracked_entry(parent.map(|p| p.as_ref()))
            } else {
                None
            };
            if let Some(te) = te {
                if let Some(own) = s.entry(te).owner {
                    let own_ref = s.container_mut(own);
                    if own_ref.cx.is_some() && own_ref.last_head == Some(cx_ptr) {
                        own_ref.last_head =
                            if parent == own_ref.cx { next_child(cx_ptr.as_ref()).map(CtxPtr::from_ref) } else { None };
                    }
                }
            } else if let Some(c) = c
                && s.container(c).cx != s.cache_root
                && let Some(pc) = parent.and_then(|p| s.find_container(p))
            {
                let pc_ref = s.container_mut(pc);
                if pc_ref.last_head == Some(cx_ptr) {
                    pc_ref.last_head = next_child(cx_ptr.as_ref()).map(CtxPtr::from_ref);
                }
            }
            if Some(cx_ptr) != s.cache_root && parent.is_some() {
                set_parent(cx_ptr.as_ref(), None);
            }
            s.evicting = false;
            s.deleting_cx = Some(cx_ptr);
            (was_ev, prev_del, ate)
        });
        crate::crt::host::pg_syms::MemoryContextDelete(cx);
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            s.deleting_cx = prev_deleting;
            s.evicting = was_evicting;
            if let Some(ate) = ate {
                let live = {
                    let ate_ref = s.entry(ate);
                    !ate_ref.detached && ate_ref.cx.is_some()
                };
                if live {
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
        let tracked = !cx.is_null() && CACHE.with(|c| c.borrow().in_budget(cx.as_ref()));
        crate::pg::externs::sift_par_host_pfree(ptr.cast());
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
            let p = context_parent(&*c).map_or(core::ptr::null_mut(), HostMemCtx::as_ptr);
            (c, p)
        };
        let tracked = CACHE.with(|c| c.borrow().in_budget(cx.as_ref()));
        crate::crt::host::pg_syms::hash_destroy(hash.cast());
        if tracked {
            return host_result!(sift_rs_r3_cache_resync_context(survivor));
        }
        Ok(())
    }
}
