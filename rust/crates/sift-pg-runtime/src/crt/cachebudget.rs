pub(crate) use super::memtrack::CMemContextCallback;
use super::{PhaseVisit, sift_r3_host_phase_visit};
pub(crate) use crate::crt::host::cache_prog::{
    sift_r3_host_cache_create_retired, sift_r3_host_cache_create_root,
    sift_r3_host_cache_create_slab, sift_r3_host_cache_slab_alloc, sift_r3_host_cache_step_lookup,
    sift_r3_host_hash_destroy, sift_r3_host_mcxt_delete, sift_r3_host_mcxt_firstchild,
    sift_r3_host_mcxt_nextchild, sift_r3_host_mcxt_parent, sift_r3_host_mcxt_register_cb,
    sift_r3_host_mcxt_set_parent, sift_r3_host_pfree,
};
pub(crate) use crate::pg::externs::{
    sift_r3_host_cache_create_child, sift_r3_host_mcxt_allocated, sift_r3_host_mcxt_chunk_ctx,
};
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use std::collections::{HashMap, HashSet};
pub const SIFT_CACHE_MAX_KINDS: usize = 128;
pub const CACHE_MAX_CONTAINERS: usize = SIFT_CACHE_MAX_KINDS + 16;
pub const CACHE_TRIM_BYTES: usize = 256 * 1024;
pub const CACHE_IDLE_TRIM_FREE_BYTES: usize = 2 * 1024 * 1024;
pub const CACHE_UNSEEN_SYNC_COMMITS: u32 = 256;
pub use sift_pg_col::host::types::CCacheKind;
#[repr(C)]
#[derive(Debug)]
pub struct CContainerSlot {
    pub cx: *mut HostMemCtx,
    pub reset_cx: *mut HostMemCtx,
    pub parent_cx: *mut HostMemCtx,
    pub last_head: *mut HostMemCtx,
    pub last_self: usize,
    pub cb: CMemContextCallback,
    pub pending_reset: bool,
    pub is_overflow: bool,
    pub detached: bool,
    pub scan_children: bool,
    pub present: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct CEntrySlot {
    pub cb: CMemContextCallback,
    pub cx: *mut HostMemCtx,
    pub owner: *mut CContainerSlot,
    pub accounted: usize,
    pub detached: bool,
    pub present: bool,
    pub reset_parent: *mut HostMemCtx,
}
pub(crate) struct CacheState {
    pub cache_root: *mut HostMemCtx,
    pub retired_root: *mut HostMemCtx,
    pub track_cx: *mut HostMemCtx,
    pub deleting_cx: *mut HostMemCtx,
    pub charged: *mut HostMemCtx,
    pub charged_cb: Box<CMemContextCallback>,
    pub inline_containers: Box<[CContainerSlot; CACHE_MAX_CONTAINERS]>,
    pub all_containers: Vec<*mut CContainerSlot>,
    pub container_by_cx: HashMap<usize, *mut CContainerSlot>,
    pub entry_by_cx: HashMap<usize, *mut CEntrySlot>,
    pub active_entries: HashSet<usize>,
    pub pending_entry_resets: Vec<*mut CEntrySlot>,
    pub reserved_entry: *mut CEntrySlot,
    pub live_slots: usize,
    pub has_pending_resets: bool,
    pub evicting: bool,
    pub backend_cache_explicit: bool,
    pub kinds: [*const CCacheKind; SIFT_CACHE_MAX_KINDS],
    pub nkinds: usize,
    pub evictions: [u64; SIFT_CACHE_MAX_KINDS],
    pub clock_now: u64,
    pub xact_floor: u64,
    pub reclaimed: usize,
    pub tracked_bytes: usize,
    pub total_bytes: usize,
    pub unseen_room: usize,
    pub unseen_commits: u32,
    pub track_header: usize,
}
sift_pg_base::from_zeros!(CContainerSlot);
impl CacheState {
    fn new() -> Self {
        use sift_pg_base::zero::FromZeros;
        let inline_containers: Box<[CContainerSlot; CACHE_MAX_CONTAINERS]> =
            sift_pg_base::guard::boxed_array(CContainerSlot::new_zeroed);
        Self {
            cache_root: core::ptr::null_mut(),
            retired_root: core::ptr::null_mut(),
            track_cx: core::ptr::null_mut(),
            deleting_cx: core::ptr::null_mut(),
            charged: core::ptr::null_mut(),
            charged_cb: Box::new(CMemContextCallback {
                func: None,
                arg: core::ptr::null_mut(),
                next: core::ptr::null_mut(),
            }),
            inline_containers,
            all_containers: Vec::new(),
            container_by_cx: HashMap::new(),
            entry_by_cx: HashMap::new(),
            active_entries: HashSet::new(),
            pending_entry_resets: Vec::new(),
            reserved_entry: core::ptr::null_mut(),
            live_slots: 0,
            has_pending_resets: false,
            evicting: false,
            backend_cache_explicit: false,
            kinds: [core::ptr::null(); SIFT_CACHE_MAX_KINDS],
            nkinds: 0,
            evictions: [0; SIFT_CACHE_MAX_KINDS],
            clock_now: 0,
            xact_floor: 0,
            reclaimed: 0,
            tracked_bytes: 0,
            total_bytes: 0,
            unseen_room: 0,
            unseen_commits: 0,
            track_header: 0,
        }
    }
    pub(crate) fn extra_bytes(&self) -> usize {
        unsafe {
            let charged_b = if self.charged.is_null() {
                0
            } else {
                sift_r3_host_mcxt_allocated(self.charged, true)
            };
            let track_b = if self.track_cx.is_null() {
                0
            } else {
                self.track_header + sift_r3_host_mcxt_allocated(self.track_cx, false)
            };
            charged_b + track_b
        }
    }
    pub(crate) fn update_total(&mut self) {
        self.total_bytes = self.tracked_bytes + self.extra_bytes();
    }
    pub(crate) fn apply_delta(&mut self, before: usize, after: usize) {
        sift_maint::progress_fmt::apply_cache_delta(
            &mut self.tracked_bytes,
            &mut self.unseen_room,
            before,
            after,
        );
    }
    pub(crate) fn container_lookup(&self, cx: *mut HostMemCtx) -> *mut CContainerSlot {
        sift_r3_host_phase_visit(PhaseVisit::CacheContainerLookup as i32);
        if cx.is_null() {
            return core::ptr::null_mut();
        }
        self.container_by_cx
            .get(&(cx as usize))
            .copied()
            .unwrap_or(core::ptr::null_mut())
    }
    pub(crate) fn find_container_raw(&self, cx: *mut HostMemCtx) -> *mut CContainerSlot {
        let c = self.container_lookup(cx);
        if !c.is_null() && !unsafe { &*c }.cx.is_null() {
            c
        } else {
            core::ptr::null_mut()
        }
    }
    pub(crate) fn find_any_tracked_entry(&self, cx: *mut HostMemCtx) -> *mut CEntrySlot {
        sift_r3_host_cache_step_lookup();
        sift_r3_host_phase_visit(PhaseVisit::CacheFindAnyTrackedEntry as i32);
        if cx.is_null() {
            return core::ptr::null_mut();
        }
        self.entry_by_cx
            .get(&(cx as usize))
            .copied()
            .unwrap_or(core::ptr::null_mut())
    }
    pub(crate) fn find_tracked_entry(&self, cx: *mut HostMemCtx) -> *mut CEntrySlot {
        let te = self.find_any_tracked_entry(cx);
        if !te.is_null() && !unsafe { &*te }.detached {
            te
        } else {
            core::ptr::null_mut()
        }
    }
    pub(crate) fn in_budget(&self, mut cx: *mut HostMemCtx) -> bool {
        while !cx.is_null() {
            if cx == self.cache_root || cx == self.charged {
                return true;
            }
            cx = unsafe { sift_r3_host_mcxt_parent(cx) };
        }
        false
    }
    pub(crate) fn is_under_deleting(&self, cx: *mut HostMemCtx) -> bool {
        if self.deleting_cx.is_null() {
            return false;
        }
        let mut p = cx;
        while !p.is_null() {
            if p == self.deleting_cx {
                return true;
            }
            p = unsafe { sift_r3_host_mcxt_parent(p) };
        }
        false
    }
    pub(crate) fn ancestor_tracked_entry(&self, mut cx: *mut HostMemCtx) -> *mut CEntrySlot {
        while !cx.is_null() && cx != self.cache_root {
            let te = self.find_tracked_entry(cx);
            if !te.is_null() {
                return te;
            }
            cx = unsafe { sift_r3_host_mcxt_parent(cx) };
        }
        core::ptr::null_mut()
    }
}
sift_pg_base::pg_backend_local! {
    pub(crate) static CACHE: RefCell<CacheState> = RefCell::new(CacheState::new());
}
#[inline]
const fn tracking_slot_size() -> usize {
    let a = core::mem::size_of::<CContainerSlot>();
    let b = core::mem::size_of::<CEntrySlot>();
    let m = if a > b { a } else { b };
    (m + 7) & !7
}
pub(crate) fn alloc_tracking_slot<T>() -> Result<*mut T, SiftError> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::CacheTrackingSlot as i32);
        let size = tracking_slot_size();
        let mut track_cx = CACHE.with(|c| c.borrow().track_cx);
        if track_cx.is_null() {
            let (cx, hdr) = sift_r3_host_cache_create_slab(size)?;
            track_cx = cx;
            CACHE.with(|c| {
                let mut s = c.borrow_mut();
                s.track_cx = track_cx;
                s.track_header = hdr;
            });
        }
        let ptr = sift_r3_host_cache_slab_alloc(track_cx, size)?;
        CACHE.with(|c| c.borrow_mut().live_slots += 1);
        Ok(ptr.cast())
    }
}
pub(crate) fn free_tracking_slot(slot: *mut sift_abi::HostSlot) {
    CACHE.with(|c| c.borrow_mut().live_slots -= 1);
    unsafe { sift_r3_host_pfree(slot.cast()) };
}
fn release_tracking_entry(te: *mut CEntrySlot) {
    CACHE.with(|c| {
        let mut s = c.borrow_mut();
        let cx = unsafe { &*te }.cx;
        s.entry_by_cx.remove(&(cx as usize));
        s.active_entries.remove(&(te as usize));
    });
    free_tracking_slot(te.cast());
}
pub(crate) fn free_container(c: *mut CContainerSlot) {
    unsafe {
        if (&*c).is_overflow {
            free_tracking_slot(c.cast());
        } else {
            *c = <CContainerSlot as sift_pg_base::zero::FromZeros>::new_zeroed();
        }
    }
}
fn unlink_container(s: &mut CacheState, c: *mut CContainerSlot) {
    let (cx, reset_cx) = unsafe {
        sift_r3_host_phase_visit(PhaseVisit::CacheReleaseContainerSlot as i32);
        let slot = &*c;
        (slot.cx, slot.reset_cx)
    };
    for key in [cx, reset_cx] {
        if !key.is_null() {
            s.container_by_cx.remove(&(key as usize));
        }
    }
    s.all_containers.retain(|&p| p != c);
}
pub(crate) fn release_container_slot(s: &mut CacheState, c: *mut CContainerSlot) -> bool {
    unlink_container(s, c);
    let slot = unsafe { &mut *c };
    slot.detached = !slot.cx.is_null();
    !slot.detached
}
pub(crate) fn detach_tracked_entry(s: &mut CacheState, te: *mut CEntrySlot) {
    unsafe {
        let entry = &mut *te;
        if entry.detached {
            return;
        }
        let (owner, cx) = (entry.owner, entry.cx);
        if !owner.is_null() {
            let own = &mut *owner;
            if !own.cx.is_null() && own.last_head == cx {
                own.last_head = if sift_r3_host_mcxt_parent(cx) == own.cx {
                    sift_r3_host_mcxt_nextchild(cx)
                } else {
                    core::ptr::null_mut()
                };
            }
        }
        s.tracked_bytes = s.tracked_bytes.saturating_sub(entry.accounted);
        s.active_entries.remove(&(te as usize));
        entry.owner = core::ptr::null_mut();
        entry.accounted = 0;
        entry.detached = true;
    }
}
pub(crate) fn resync_entry(s: &mut CacheState, te: *mut CEntrySlot) -> usize {
    unsafe {
        let entry = &mut *te;
        let cur = sift_r3_host_mcxt_allocated(entry.cx, true);
        let gained = cur.saturating_sub(entry.accounted);
        s.apply_delta(entry.accounted, cur);
        entry.accounted = cur;
        gained
    }
}
unsafe extern "C" fn entry_reset_cb(arg: *mut c_void) {
    let te = arg.cast::<CEntrySlot>();
    let mut should_release = false;
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        unsafe {
            let entry = &mut *te;
            let cx = entry.cx;
            if entry.detached {
                should_release = true;
                return;
            }
            let owner = entry.owner;
            let owner_cx = if !owner.is_null() {
                let own = &mut *owner;
                if !own.cx.is_null() && own.last_head == cx {
                    own.last_head = if sift_r3_host_mcxt_parent(cx) == own.cx {
                        sift_r3_host_mcxt_nextchild(cx)
                    } else {
                        core::ptr::null_mut()
                    };
                }
                own.cx
            } else {
                core::ptr::null_mut()
            };
            s.tracked_bytes = s.tracked_bytes.saturating_sub(entry.accounted);
            s.update_total();
            s.active_entries.remove(&(te as usize));
            entry.accounted = 0;
            if s.is_under_deleting(cx) {
                should_release = true;
            } else {
                entry.reset_parent = owner_cx;
                entry.owner = core::ptr::null_mut();
                s.pending_entry_resets.push(te);
                s.has_pending_resets = true;
            }
        }
    });
    if should_release {
        release_tracking_entry(te);
    }
}
unsafe extern "C" fn container_reset_cb(arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
        let c = arg.cast::<CContainerSlot>();
        let mut should_free = false;
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            unsafe {
                let (cx, detached, last_self) = {
                    let slot = &*c;
                    (slot.cx, slot.detached, slot.last_self)
                };
                if detached {
                    should_free = true;
                    return;
                }
                s.tracked_bytes = s.tracked_bytes.saturating_sub(last_self);
                s.update_total();
                let cache_root = s.cache_root;
                let root_slot = &mut s.inline_containers[0];
                if cx != cache_root && !root_slot.cx.is_null() && root_slot.last_head == cx {
                    root_slot.last_head = if sift_r3_host_mcxt_parent(cx) == root_slot.cx {
                        sift_r3_host_mcxt_nextchild(cx)
                    } else {
                        core::ptr::null_mut()
                    };
                }
                if s.is_under_deleting(cx) {
                    if cx == s.cache_root {
                        s.cache_root = core::ptr::null_mut();
                    }
                    unlink_container(&mut s, c);
                    should_free = true;
                    return;
                }
                let slot = &mut *c;
                slot.reset_cx = cx;
                slot.parent_cx = sift_r3_host_mcxt_parent(cx);
                slot.cx = core::ptr::null_mut();
                slot.last_head = core::ptr::null_mut();
                slot.last_self = 0;
                slot.pending_reset = true;
                s.has_pending_resets = true;
            }
        });
        if should_free {
            free_container(c);
        }
    })
}
fn mark_children(s: &mut CacheState, parent: *mut HostMemCtx) {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::CacheMarkChildren as i32);
        let mut ch = sift_r3_host_mcxt_firstchild(parent);
        while !ch.is_null() {
            let c = s.container_lookup(ch);
            let te = s.find_any_tracked_entry(ch);
            if !c.is_null() {
                let slot = &mut *c;
                if slot.parent_cx == parent {
                    slot.present = true;
                }
            }
            if !te.is_null() {
                let entry = &mut *te;
                if entry.reset_parent == parent {
                    entry.present = true;
                }
            }
            ch = sift_r3_host_mcxt_nextchild(ch);
        }
    }
}
fn resolve_container_reset(s: &mut CacheState, c: *mut CContainerSlot) {
    unsafe {
        let parent_cx = (&*c).parent_cx;
        let parent = s.container_lookup(parent_cx);
        if !parent.is_null() && (&*parent).pending_reset {
            resolve_container_reset(s, parent);
        }
        if !parent.is_null() {
            let scan_cx = {
                let p = &mut *parent;
                if !p.cx.is_null() && !p.scan_children {
                    p.scan_children = true;
                    p.cx
                } else {
                    core::ptr::null_mut()
                }
            };
            if !scan_cx.is_null() {
                mark_children(s, scan_cx);
            }
        }
        let slot = &mut *c;
        slot.pending_reset = false;
        if !slot.present {
            return;
        }
        slot.present = false;
        slot.cx = slot.reset_cx;
        slot.reset_cx = core::ptr::null_mut();
        slot.parent_cx = core::ptr::null_mut();
        slot.last_self = sift_r3_host_mcxt_allocated(slot.cx, false);
        sift_r3_host_mcxt_register_cb(slot.cx, &raw mut slot.cb);
        s.tracked_bytes += slot.last_self;
    }
}
pub(crate) fn resolve_resets() {
    if !CACHE.with(|c| c.borrow().has_pending_resets) {
        return;
    }
    let mut to_free_containers: Vec<*mut CContainerSlot> = Vec::new();
    let mut to_free_entries: Vec<*mut CEntrySlot> = Vec::new();
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        unsafe {
            sift_r3_host_phase_visit(PhaseVisit::CacheResolvePendingResets as i32);
            s.has_pending_resets = false;
            if s.inline_containers[0].pending_reset {
                let top = s.inline_containers[0].parent_cx;
                if !top.is_null() {
                    mark_children(&mut s, top);
                }
            }
            let all_snap = s.all_containers.clone();
            for &c in &all_snap {
                if (&*c).pending_reset {
                    resolve_container_reset(&mut s, c);
                }
            }
            let pending_entries = core::mem::take(&mut s.pending_entry_resets);
            for &te in &pending_entries {
                let c = s.find_container_raw((&*te).reset_parent);
                if !c.is_null() {
                    let scan_cx = {
                        let slot = &mut *c;
                        if !slot.scan_children {
                            slot.scan_children = true;
                            slot.cx
                        } else {
                            core::ptr::null_mut()
                        }
                    };
                    if !scan_cx.is_null() {
                        mark_children(&mut s, scan_cx);
                    }
                }
            }
            let all_snap2 = s.all_containers.clone();
            for c in all_snap2 {
                let (cx_is_null, reset_cx) = {
                    let slot = &mut *c;
                    slot.scan_children = false;
                    (slot.cx.is_null(), slot.reset_cx)
                };
                if cx_is_null {
                    if reset_cx == s.cache_root {
                        s.cache_root = core::ptr::null_mut();
                    }
                    if release_container_slot(&mut s, c) {
                        to_free_containers.push(c);
                    }
                }
            }
            for te in pending_entries {
                let entry = &mut *te;
                if entry.present {
                    entry.present = false;
                    entry.owner = s.find_container_raw(entry.reset_parent);
                    entry.reset_parent = core::ptr::null_mut();
                    entry.cb = CMemContextCallback {
                        func: Some(entry_reset_cb),
                        arg: te.cast(),
                        next: core::ptr::null_mut(),
                    };
                    entry.accounted = sift_r3_host_mcxt_allocated(entry.cx, true);
                    sift_r3_host_mcxt_register_cb(entry.cx, &raw mut entry.cb);
                    s.tracked_bytes += entry.accounted;
                    s.active_entries.insert(te as usize);
                } else {
                    s.entry_by_cx.remove(&(entry.cx as usize));
                    s.active_entries.remove(&(te as usize));
                    to_free_entries.push(te);
                }
            }
            s.update_total();
        }
    });
    for c in to_free_containers {
        free_container(c);
    }
    for te in to_free_entries {
        free_tracking_slot(te.cast());
    }
}
pub(crate) fn register_container(cx: *mut HostMemCtx) -> Result<*mut CContainerSlot, SiftError> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::CacheRegisterContainer as i32);
        resolve_resets();
        let existing = CACHE.with(|c| c.borrow().find_container_raw(cx));
        if !existing.is_null() {
            return Ok(existing);
        }
        let mut inline_slot: *mut CContainerSlot = core::ptr::null_mut();
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            for i in 0..CACHE_MAX_CONTAINERS {
                let c = &mut s.inline_containers[i];
                if c.cx.is_null() && !c.pending_reset {
                    inline_slot = c;
                    break;
                }
            }
        });
        let slot_ptr = if !inline_slot.is_null() {
            inline_slot
        } else {
            let raw = alloc_tracking_slot::<CContainerSlot>()?;
            (&mut *raw).is_overflow = true;
            raw
        };
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let self_b = sift_r3_host_mcxt_allocated(cx, false);
            let slot = &mut *slot_ptr;
            slot.cx = cx;
            slot.last_self = self_b;
            slot.last_head = sift_r3_host_mcxt_firstchild(cx);
            slot.cb = CMemContextCallback {
                func: Some(container_reset_cb),
                arg: slot_ptr.cast(),
                next: core::ptr::null_mut(),
            };
            s.container_by_cx.insert(cx as usize, slot_ptr);
            s.all_containers.push(slot_ptr);
            sift_r3_host_mcxt_register_cb(cx, &raw mut slot.cb);
            s.tracked_bytes += self_b;
        });
        Ok(slot_ptr)
    }
}
pub(crate) fn track_entry(
    cx: *mut HostMemCtx,
    owner: *mut CContainerSlot,
) -> Result<usize, SiftError> {
    unsafe {
        let existing = CACHE.with(|cell| {
            let s = cell.borrow();
            if !s.find_container_raw(cx).is_null() {
                return Some((core::ptr::null_mut(), true));
            }
            let te = s.find_any_tracked_entry(cx);
            if !te.is_null() {
                Some((te, false))
            } else {
                None
            }
        });
        let te = match existing {
            Some((_, true)) => return Ok(0),
            Some((te, false)) => {
                let entry = &mut *te;
                if !entry.detached {
                    return Ok(0);
                }
                entry.detached = false;
                te
            }
            None => {
                let reserved = CACHE.with(|cell| {
                    let mut s = cell.borrow_mut();
                    let r = s.reserved_entry;
                    s.reserved_entry = core::ptr::null_mut();
                    r
                });
                let slot_ptr = if !reserved.is_null() {
                    reserved
                } else {
                    alloc_tracking_slot::<CEntrySlot>()?
                };
                let cb_ptr = CACHE.with(|cell| {
                    let mut s = cell.borrow_mut();
                    let slot = &mut *slot_ptr;
                    slot.cx = cx;
                    s.entry_by_cx.insert(cx as usize, slot_ptr);
                    slot.cb = CMemContextCallback {
                        func: Some(entry_reset_cb),
                        arg: slot_ptr.cast(),
                        next: core::ptr::null_mut(),
                    };
                    &raw mut slot.cb
                });
                sift_r3_host_mcxt_register_cb(cx, cb_ptr);
                slot_ptr
            }
        };
        let sz = CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let entry = &mut *te;
            let sz = sift_r3_host_mcxt_allocated(cx, true);
            entry.owner = owner;
            entry.accounted = sz;
            s.tracked_bytes += sz;
            s.unseen_commits = 0;
            s.unseen_room = s.unseen_room.saturating_sub(sz);
            s.active_entries.insert(te as usize);
            sz
        });
        Ok(sz)
    }
}
fn sync_child_entry(
    c: *mut CContainerSlot,
    ch: *mut HostMemCtx,
    exact_sum: bool,
) -> Result<usize, SiftError> {
    let fast = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if !s.find_container_raw(ch).is_null() {
            return Some(0);
        }
        let te = s.find_tracked_entry(ch);
        if !te.is_null() {
            unsafe {
                let old_owner = (&*te).owner;
                if !old_owner.is_null() && old_owner != c {
                    let own = &mut *old_owner;
                    if own.last_head == ch {
                        own.last_head = core::ptr::null_mut();
                    }
                }
                (&mut *te).owner = c;
                let v = if exact_sum {
                    let a = sift_r3_host_mcxt_allocated(ch, true);
                    (&mut *te).accounted = a;
                    a
                } else {
                    resync_entry(&mut s, te)
                };
                return Some(v);
            }
        }
        None
    });
    if let Some(v) = fast {
        return Ok(v);
    }
    track_entry(ch, c)
}
pub(crate) fn cache_sync_container(c: *mut CContainerSlot) -> Result<usize, SiftError> {
    unsafe {
        let mut gained = 0usize;
        let mut new_children: Vec<*mut HostMemCtx> = Vec::new();
        let mut head_after: *mut HostMemCtx = core::ptr::null_mut();
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let slot = &mut *c;
            let cx = slot.cx;
            if cx.is_null() {
                return;
            }
            let self_b = sift_r3_host_mcxt_allocated(cx, false);
            if self_b != slot.last_self {
                if self_b > slot.last_self {
                    gained += self_b - slot.last_self;
                }
                s.apply_delta(slot.last_self, self_b);
                slot.last_self = self_b;
            }
            let mut last_head = slot.last_head;
            if !last_head.is_null() && sift_r3_host_mcxt_parent(last_head) != cx {
                let moved = s.find_tracked_entry(last_head);
                if !moved.is_null() && !s.in_budget((&*moved).cx) {
                    detach_tracked_entry(&mut s, moved);
                }
                slot.last_head = core::ptr::null_mut();
                last_head = core::ptr::null_mut();
            }
            let fc = sift_r3_host_mcxt_firstchild(cx);
            if fc != last_head {
                let mut ch = fc;
                while !ch.is_null() && ch != last_head {
                    new_children.push(ch);
                    ch = sift_r3_host_mcxt_nextchild(ch);
                }
                head_after = fc;
            }
        });
        for ch in new_children {
            gained += sync_child_entry(c, ch, false)?;
        }
        if !head_after.is_null() {
            (&mut *c).last_head = head_after;
        }
        Ok(gained)
    }
}
pub(crate) fn cache_sync_fast() -> Result<usize, SiftError> {
    resolve_resets();
    let containers = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.cache_root.is_null() {
            s.update_total();
            return None;
        }
        Some(s.all_containers.clone())
    });
    let Some(list) = containers else {
        return Ok(0);
    };
    let mut gained = 0usize;
    for c in list {
        if !unsafe { &*c }.cx.is_null() {
            gained += cache_sync_container(c)?;
        }
    }
    CACHE.with(|cell| cell.borrow_mut().update_total());
    Ok(gained)
}
pub(crate) fn cache_reconcile() -> Result<(), SiftError> {
    unsafe {
        resolve_resets();
        let mut free_list: Vec<*mut CContainerSlot> = Vec::new();
        let work = CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            if s.cache_root.is_null() {
                s.tracked_bytes = 0;
                s.unseen_room = 0;
                s.unseen_commits = 0;
                s.update_total();
                return None;
            }
            let entries: Vec<*mut CEntrySlot> = s
                .active_entries
                .iter()
                .map(|&a| a as *mut CEntrySlot)
                .collect();
            for te in entries {
                let cx = (&*te).cx;
                if cx.is_null() || !s.in_budget(cx) {
                    detach_tracked_entry(&mut s, te);
                }
            }
            let all = s.all_containers.clone();
            let mut live: Vec<(*mut CContainerSlot, Vec<*mut sift_abi::HostMemCtx>, usize)> =
                Vec::new();
            for c in all {
                let (cx, last_self) = {
                    let slot = &*c;
                    (slot.cx, slot.last_self)
                };
                if cx.is_null() {
                    continue;
                }
                if cx != s.cache_root && !s.in_budget(cx) {
                    s.tracked_bytes = s.tracked_bytes.saturating_sub(last_self);
                    if release_container_slot(&mut s, c) {
                        free_list.push(c);
                    }
                    continue;
                }
                let self_b = sift_r3_host_mcxt_allocated(cx, false);
                let mut kids = Vec::new();
                let mut ch = sift_r3_host_mcxt_firstchild(cx);
                while !ch.is_null() {
                    kids.push(ch);
                    ch = sift_r3_host_mcxt_nextchild(ch);
                }
                let slot = &mut *c;
                slot.last_self = self_b;
                slot.last_head = sift_r3_host_mcxt_firstchild(cx);
                live.push((c, kids, self_b));
            }
            Some(live)
        });
        for c in free_list {
            free_container(c);
        }
        let Some(live) = work else {
            return Ok(());
        };
        let mut sum = 0usize;
        for (c, kids, self_b) in live {
            sum += self_b;
            for ch in kids {
                sum += sync_child_entry(c, ch, true)?;
            }
        }
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            s.tracked_bytes = sum;
            s.update_total();
            s.unseen_room = 0;
            s.unseen_commits = 0;
        });
        Ok(())
    }
}
