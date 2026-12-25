//! Rust cutover of `src/core/cachebudget.c` (context/entry tracking, reset resolution, adopt, delete, sync).

pub(crate) use crate::r3_core_ffi::crt::cache_prog::{
    sift_r3_host_cache_create_retired, sift_r3_host_cache_create_root,
    sift_r3_host_cache_create_slab, sift_r3_host_cache_slab_alloc, sift_r3_host_cache_step_lookup,
    sift_r3_host_hash_destroy, sift_r3_host_mcxt_delete, sift_r3_host_mcxt_firstchild,
    sift_r3_host_mcxt_nextchild, sift_r3_host_mcxt_parent, sift_r3_host_mcxt_register_cb,
    sift_r3_host_mcxt_set_parent, sift_r3_host_pfree,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use std::collections::{HashMap, HashSet};

pub(crate) use super::memtrack::CMemContextCallback;
use super::{R3PhaseVisit, sift_r3_host_phase_visit};
use crate::r3_f1_ws_ffi::scan::check_status;

pub const SIFT_CACHE_MAX_KINDS: usize = 128;
pub const CACHE_MAX_CONTAINERS: usize = SIFT_CACHE_MAX_KINDS + 16;
pub const CACHE_TRIM_BYTES: usize = 256 * 1024;
pub const CACHE_IDLE_TRIM_FREE_BYTES: usize = 2 * 1024 * 1024;
pub const CACHE_UNSEEN_SYNC_COMMITS: u32 = 256;

#[repr(C)]
#[derive(Debug)]
pub struct CCacheKind {
    pub name: *const c_char,
    pub oldest: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub evict_one: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    pub counts: *mut c_void,
    pub bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    pub ctx: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct CContainerSlot {
    pub cx: *mut c_void,
    pub reset_cx: *mut c_void,
    pub parent_cx: *mut c_void,
    pub last_head: *mut c_void,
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
    pub cx: *mut c_void,
    pub owner: *mut CContainerSlot,
    pub accounted: usize,
    pub detached: bool,
    pub present: bool,
    pub reset_parent: *mut c_void,
}

pub(crate) struct CacheState {
    pub cache_root: *mut c_void,
    pub retired_root: *mut c_void,
    pub track_cx: *mut c_void,
    pub deleting_cx: *mut c_void,
    pub charged: *mut c_void,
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

fn zero_container() -> CContainerSlot {
    CContainerSlot {
        cx: core::ptr::null_mut(),
        reset_cx: core::ptr::null_mut(),
        parent_cx: core::ptr::null_mut(),
        last_head: core::ptr::null_mut(),
        last_self: 0,
        cb: CMemContextCallback {
            func: None,
            arg: core::ptr::null_mut(),
            next: core::ptr::null_mut(),
        },
        pending_reset: false,
        is_overflow: false,
        detached: false,
        scan_children: false,
        present: false,
    }
}

impl CacheState {
    fn new() -> Self {
        let inline_vec: Vec<CContainerSlot> = (0..CACHE_MAX_CONTAINERS)
            .map(|_| zero_container())
            .collect();
        let inline_containers: Box<[CContainerSlot; CACHE_MAX_CONTAINERS]> = inline_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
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
        // SAFETY: `MemoryContextMemAllocated` is infallible on valid PG contexts.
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
        if after >= before {
            let gain = after - before;
            self.tracked_bytes += gain;
            self.unseen_room = self.unseen_room.saturating_sub(gain);
        } else {
            self.tracked_bytes = self.tracked_bytes.saturating_sub(before - after);
        }
    }

    pub(crate) fn container_lookup(&self, cx: *mut c_void) -> *mut CContainerSlot {
        // SAFETY: phase visit hook.
        unsafe { sift_r3_host_phase_visit(R3PhaseVisit::CacheContainerLookup as i32) };
        if cx.is_null() {
            return core::ptr::null_mut();
        }
        self.container_by_cx
            .get(&(cx as usize))
            .copied()
            .unwrap_or(core::ptr::null_mut())
    }

    pub(crate) fn find_container_raw(&self, cx: *mut c_void) -> *mut CContainerSlot {
        let c = self.container_lookup(cx);
        // SAFETY: `c` is a live `CContainerSlot` if non-null.
        if !c.is_null() && !unsafe { (*c).cx }.is_null() {
            c
        } else {
            core::ptr::null_mut()
        }
    }

    pub(crate) fn find_any_tracked_entry(&self, cx: *mut c_void) -> *mut CEntrySlot {
        // SAFETY: step & phase visit hook.
        unsafe {
            sift_r3_host_cache_step_lookup();
            sift_r3_host_phase_visit(R3PhaseVisit::CacheFindAnyTrackedEntry as i32);
        }
        if cx.is_null() {
            return core::ptr::null_mut();
        }
        self.entry_by_cx
            .get(&(cx as usize))
            .copied()
            .unwrap_or(core::ptr::null_mut())
    }

    pub(crate) fn find_tracked_entry(&self, cx: *mut c_void) -> *mut CEntrySlot {
        let te = self.find_any_tracked_entry(cx);
        // SAFETY: `te` is live if non-null.
        if !te.is_null() && !unsafe { (*te).detached } {
            te
        } else {
            core::ptr::null_mut()
        }
    }

    pub(crate) fn in_budget(&self, mut cx: *mut c_void) -> bool {
        while !cx.is_null() {
            if cx == self.cache_root || cx == self.charged {
                return true;
            }
            // SAFETY: reading `cx->parent` is infallible.
            cx = unsafe { sift_r3_host_mcxt_parent(cx) };
        }
        false
    }

    pub(crate) fn is_under_deleting(&self, cx: *mut c_void) -> bool {
        if self.deleting_cx.is_null() {
            return false;
        }
        let mut p = cx;
        while !p.is_null() {
            if p == self.deleting_cx {
                return true;
            }
            // SAFETY: reading `p->parent` is infallible.
            p = unsafe { sift_r3_host_mcxt_parent(p) };
        }
        false
    }

    pub(crate) fn ancestor_tracked_entry(&self, mut cx: *mut c_void) -> *mut CEntrySlot {
        while !cx.is_null() && cx != self.cache_root {
            let te = self.find_tracked_entry(cx);
            if !te.is_null() {
                return te;
            }
            // SAFETY: reading `cx->parent` is infallible.
            cx = unsafe { sift_r3_host_mcxt_parent(cx) };
        }
        core::ptr::null_mut()
    }
}

thread_local! {
    pub(crate) static CACHE: RefCell<CacheState> = RefCell::new(CacheState::new());
}

unsafe extern "C" {
    pub(crate) fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize;
    pub(crate) fn sift_r3_host_mcxt_chunk_ctx(ptr: *mut c_void) -> *mut c_void;
    pub(crate) fn sift_r3_host_cache_create_child(
        parent: *mut c_void,
        name: *const c_char,
        out_cx: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
const fn tracking_slot_size() -> usize {
    let a = core::mem::size_of::<CContainerSlot>();
    let b = core::mem::size_of::<CEntrySlot>();
    let m = if a > b { a } else { b };
    (m + 7) & !7
}

pub(crate) fn alloc_tracking_slot(err: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::CacheTrackingSlot as i32) };
    let size = tracking_slot_size();
    let mut track_cx = CACHE.with(|c| c.borrow().track_cx);
    if track_cx.is_null() {
        let mut hdr = 0usize;
        // SAFETY: creates `SiftCacheBudgetTrack` SlabContext inside `SIFT_HOST_TRY`.
        check_status(unsafe {
            sift_r3_host_cache_create_slab(size, &mut track_cx, &mut hdr, err)
        })?;
        CACHE.with(|c| {
            let mut s = c.borrow_mut();
            s.track_cx = track_cx;
            s.track_header = hdr;
        });
    }
    let mut ptr: *mut c_void = core::ptr::null_mut();
    // SAFETY: allocates zeroed slot from `track_cx` inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_r3_host_cache_slab_alloc(track_cx, size, &mut ptr, err) })?;
    CACHE.with(|c| c.borrow_mut().live_slots += 1);
    Ok(ptr)
}

pub(crate) fn free_tracking_slot(slot: *mut c_void) {
    CACHE.with(|c| c.borrow_mut().live_slots -= 1);
    // SAFETY: `slot` came from `alloc_tracking_slot` and no map refers to it any more.
    unsafe { sift_r3_host_pfree(slot) };
}

fn release_tracking_entry(te: *mut CEntrySlot) {
    CACHE.with(|c| {
        let mut s = c.borrow_mut();
        // SAFETY: `te` is a valid `CEntrySlot`.
        let cx = unsafe { (*te).cx };
        s.entry_by_cx.remove(&(cx as usize));
        s.active_entries.remove(&(te as usize));
    });
    free_tracking_slot(te.cast::<c_void>());
}

pub(crate) fn free_container(c: *mut CContainerSlot) {
    // SAFETY: `c` is either overflow (slab-allocated) or inline in `inline_containers`.
    unsafe {
        if (*c).is_overflow {
            free_tracking_slot(c.cast::<c_void>());
        } else {
            *c = zero_container();
        }
    }
}

/// Drops every lookup of `c`; must run while `c` still names its context (`cx` or `reset_cx`).
fn unlink_container(s: &mut CacheState, c: *mut CContainerSlot) {
    // SAFETY: phase visit hook + `c` is a live `CContainerSlot`.
    let (cx, reset_cx) = unsafe {
        sift_r3_host_phase_visit(R3PhaseVisit::CacheReleaseContainerSlot as i32);
        ((*c).cx, (*c).reset_cx)
    };
    for key in [cx, reset_cx] {
        if !key.is_null() {
            s.container_by_cx.remove(&(key as usize));
        }
    }
    s.all_containers.retain(|&p| p != c);
}

/// Unlinks `c`; true when the caller frees it now, false when its registered reset callback will.
pub(crate) fn release_container_slot(s: &mut CacheState, c: *mut CContainerSlot) -> bool {
    unlink_container(s, c);
    // SAFETY: `c` is a live `CContainerSlot`.
    unsafe {
        (*c).detached = !(*c).cx.is_null();
        !(*c).detached
    }
}

pub(crate) fn detach_tracked_entry(s: &mut CacheState, te: *mut CEntrySlot) {
    // SAFETY: `te` and `owner` are valid pointers.
    unsafe {
        if (*te).detached {
            return;
        }
        let owner = (*te).owner;
        let cx = (*te).cx;
        if !owner.is_null() && !(*owner).cx.is_null() && (*owner).last_head == cx {
            (*owner).last_head = if sift_r3_host_mcxt_parent(cx) == (*owner).cx {
                sift_r3_host_mcxt_nextchild(cx)
            } else {
                core::ptr::null_mut()
            };
        }
        s.tracked_bytes = s.tracked_bytes.saturating_sub((*te).accounted);
        s.active_entries.remove(&(te as usize));
        (*te).owner = core::ptr::null_mut();
        (*te).accounted = 0;
        (*te).detached = true;
    }
}

pub(crate) fn resync_entry(s: &mut CacheState, te: *mut CEntrySlot) -> usize {
    // SAFETY: `te` and `te->cx` are valid.
    unsafe {
        let cur = sift_r3_host_mcxt_allocated((*te).cx, true);
        let gained = cur.saturating_sub((*te).accounted);
        s.apply_delta((*te).accounted, cur);
        (*te).accounted = cur;
        gained
    }
}

unsafe extern "C" fn entry_reset_cb(arg: *mut c_void) {
    let te = arg.cast::<CEntrySlot>();
    let mut should_release = false;
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `te` is valid while callback is registered.
        unsafe {
            let cx = (*te).cx;
            if (*te).detached {
                should_release = true;
                return;
            }
            let owner = (*te).owner;
            if !owner.is_null() && !(*owner).cx.is_null() && (*owner).last_head == cx {
                (*owner).last_head = if sift_r3_host_mcxt_parent(cx) == (*owner).cx {
                    sift_r3_host_mcxt_nextchild(cx)
                } else {
                    core::ptr::null_mut()
                };
            }
            s.tracked_bytes = s.tracked_bytes.saturating_sub((*te).accounted);
            s.update_total();
            s.active_entries.remove(&(te as usize));
            (*te).accounted = 0;
            if s.is_under_deleting(cx) {
                should_release = true;
            } else {
                (*te).reset_parent = if owner.is_null() {
                    core::ptr::null_mut()
                } else {
                    (*owner).cx
                };
                (*te).owner = core::ptr::null_mut();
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
    let c = arg.cast::<CContainerSlot>();
    let mut should_free = false;
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `c` is valid while callback is registered.
        unsafe {
            let cx = (*c).cx;
            if (*c).detached {
                should_free = true;
                return;
            }
            s.tracked_bytes = s.tracked_bytes.saturating_sub((*c).last_self);
            s.update_total();
            let root_slot = &raw mut s.inline_containers[0];
            if cx != s.cache_root && !(*root_slot).cx.is_null() && (*root_slot).last_head == cx {
                (*root_slot).last_head = if sift_r3_host_mcxt_parent(cx) == (*root_slot).cx {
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
            (*c).reset_cx = cx;
            (*c).parent_cx = sift_r3_host_mcxt_parent(cx);
            (*c).cx = core::ptr::null_mut();
            (*c).last_head = core::ptr::null_mut();
            (*c).last_self = 0;
            (*c).pending_reset = true;
            s.has_pending_resets = true;
        }
    });
    if should_free {
        free_container(c);
    }
}

fn mark_children(s: &mut CacheState, parent: *mut c_void) {
    // SAFETY: phase visit + walks `parent->firstchild` chain.
    unsafe {
        sift_r3_host_phase_visit(R3PhaseVisit::CacheMarkChildren as i32);
        let mut ch = sift_r3_host_mcxt_firstchild(parent);
        while !ch.is_null() {
            let c = s.container_lookup(ch);
            let te = s.find_any_tracked_entry(ch);
            if !c.is_null() && (*c).parent_cx == parent {
                (*c).present = true;
            }
            if !te.is_null() && (*te).reset_parent == parent {
                (*te).present = true;
            }
            ch = sift_r3_host_mcxt_nextchild(ch);
        }
    }
}

fn resolve_container_reset(s: &mut CacheState, c: *mut CContainerSlot) {
    // SAFETY: `c` and parent pointers are valid while resolving pending resets.
    unsafe {
        let parent = s.container_lookup((*c).parent_cx);
        if !parent.is_null() && (*parent).pending_reset {
            resolve_container_reset(s, parent);
        }
        if !parent.is_null() && !(*parent).cx.is_null() && !(*parent).scan_children {
            mark_children(s, (*parent).cx);
            (*parent).scan_children = true;
        }
        (*c).pending_reset = false;
        if !(*c).present {
            return;
        }
        (*c).present = false;
        (*c).cx = (*c).reset_cx;
        (*c).reset_cx = core::ptr::null_mut();
        (*c).parent_cx = core::ptr::null_mut();
        (*c).last_self = sift_r3_host_mcxt_allocated((*c).cx, false);
        sift_r3_host_mcxt_register_cb((*c).cx, &raw mut (*c).cb);
        s.tracked_bytes += (*c).last_self;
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
        // SAFETY: phase visit + resolves all pending container & entry resets.
        unsafe {
            sift_r3_host_phase_visit(R3PhaseVisit::CacheResolvePendingResets as i32);
            s.has_pending_resets = false;
            if s.inline_containers[0].pending_reset {
                let top = s.inline_containers[0].parent_cx;
                if !top.is_null() {
                    mark_children(&mut s, top);
                }
            }
            let all_snap = s.all_containers.clone();
            for c in &all_snap {
                if (**c).pending_reset {
                    resolve_container_reset(&mut s, *c);
                }
            }
            let pending_entries = core::mem::take(&mut s.pending_entry_resets);
            for &te in &pending_entries {
                let c = s.find_container_raw((*te).reset_parent);
                if !c.is_null() && !(*c).scan_children {
                    mark_children(&mut s, (*c).cx);
                    (*c).scan_children = true;
                }
            }
            let all_snap2 = s.all_containers.clone();
            for c in all_snap2 {
                (*c).scan_children = false;
                if (*c).cx.is_null() {
                    if (*c).reset_cx == s.cache_root {
                        s.cache_root = core::ptr::null_mut();
                    }
                    if release_container_slot(&mut s, c) {
                        to_free_containers.push(c);
                    }
                }
            }
            for te in pending_entries {
                if (*te).present {
                    (*te).present = false;
                    (*te).owner = s.find_container_raw((*te).reset_parent);
                    (*te).reset_parent = core::ptr::null_mut();
                    (*te).cb = CMemContextCallback {
                        func: Some(entry_reset_cb),
                        arg: te.cast::<c_void>(),
                        next: core::ptr::null_mut(),
                    };
                    (*te).accounted = sift_r3_host_mcxt_allocated((*te).cx, true);
                    sift_r3_host_mcxt_register_cb((*te).cx, &raw mut (*te).cb);
                    s.tracked_bytes += (*te).accounted;
                    s.active_entries.insert(te as usize);
                } else {
                    s.entry_by_cx.remove(&((*te).cx as usize));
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
        free_tracking_slot(te.cast::<c_void>());
    }
}

pub(crate) fn register_container(
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut CContainerSlot, SiftStatus> {
    // SAFETY: phase visit hook.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::CacheRegisterContainer as i32) };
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

    let slot = if !inline_slot.is_null() {
        inline_slot
    } else {
        let raw = alloc_tracking_slot(err)?.cast::<CContainerSlot>();
        // SAFETY: `raw` is a newly allocated zeroed slot.
        unsafe { (*raw).is_overflow = true };
        raw
    };

    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `slot` and `cx` are valid pointers.
        unsafe {
            let self_b = sift_r3_host_mcxt_allocated(cx, false);
            (*slot).cx = cx;
            (*slot).last_self = self_b;
            (*slot).last_head = sift_r3_host_mcxt_firstchild(cx);
            (*slot).cb = CMemContextCallback {
                func: Some(container_reset_cb),
                arg: slot.cast::<c_void>(),
                next: core::ptr::null_mut(),
            };
            s.container_by_cx.insert(cx as usize, slot);
            s.all_containers.push(slot);
            sift_r3_host_mcxt_register_cb(cx, &raw mut (*slot).cb);
            s.tracked_bytes += self_b;
        }
    });
    Ok(slot)
}

pub(crate) fn track_entry(
    cx: *mut c_void,
    owner: *mut CContainerSlot,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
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
            // SAFETY: `te` is live.
            if !unsafe { (*te).detached } {
                return Ok(0);
            }
            // SAFETY: re-attaching detached entry.
            unsafe { (*te).detached = false };
            te
        }
        None => {
            let reserved = CACHE.with(|cell| {
                let mut s = cell.borrow_mut();
                let r = s.reserved_entry;
                s.reserved_entry = core::ptr::null_mut();
                r
            });
            let slot = if !reserved.is_null() {
                reserved
            } else {
                alloc_tracking_slot(err)?.cast::<CEntrySlot>()
            };
            CACHE.with(|cell| {
                let mut s = cell.borrow_mut();
                // SAFETY: `slot` and `cx` are valid pointers.
                unsafe {
                    (*slot).cx = cx;
                    s.entry_by_cx.insert(cx as usize, slot);
                    (*slot).cb = CMemContextCallback {
                        func: Some(entry_reset_cb),
                        arg: slot.cast::<c_void>(),
                        next: core::ptr::null_mut(),
                    };
                    sift_r3_host_mcxt_register_cb(cx, &raw mut (*slot).cb);
                }
            });
            slot
        }
    };

    let sz = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `cx` and `te` are valid.
        unsafe {
            let sz = sift_r3_host_mcxt_allocated(cx, true);
            (*te).owner = owner;
            (*te).accounted = sz;
            s.tracked_bytes += sz;
            s.unseen_commits = 0;
            s.unseen_room = s.unseen_room.saturating_sub(sz);
            s.active_entries.insert(te as usize);
            sz
        }
    });
    Ok(sz)
}

fn sync_child_entry(
    c: *mut CContainerSlot,
    ch: *mut c_void,
    exact_sum: bool,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let fast = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if !s.find_container_raw(ch).is_null() {
            return Some(0);
        }
        let te = s.find_tracked_entry(ch);
        if !te.is_null() {
            // SAFETY: `te` and `c` are valid.
            unsafe {
                let old_owner = (*te).owner;
                if !old_owner.is_null() && old_owner != c && (*old_owner).last_head == ch {
                    (*old_owner).last_head = core::ptr::null_mut();
                }
                (*te).owner = c;
                let v = if exact_sum {
                    let a = sift_r3_host_mcxt_allocated(ch, true);
                    (*te).accounted = a;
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
    track_entry(ch, c, err)
}

pub(crate) fn cache_sync_container(
    c: *mut CContainerSlot,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut gained = 0usize;
    let mut new_children: Vec<*mut c_void> = Vec::new();
    let mut head_after: *mut c_void = core::ptr::null_mut();

    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `c` is a valid `CContainerSlot`.
        unsafe {
            let cx = (*c).cx;
            if cx.is_null() {
                return;
            }
            let self_b = sift_r3_host_mcxt_allocated(cx, false);
            if self_b != (*c).last_self {
                if self_b > (*c).last_self {
                    gained += self_b - (*c).last_self;
                }
                s.apply_delta((*c).last_self, self_b);
                (*c).last_self = self_b;
            }
            if !(*c).last_head.is_null() && sift_r3_host_mcxt_parent((*c).last_head) != cx {
                let moved = s.find_tracked_entry((*c).last_head);
                if !moved.is_null() && !s.in_budget((*moved).cx) {
                    detach_tracked_entry(&mut s, moved);
                }
                (*c).last_head = core::ptr::null_mut();
            }
            let fc = sift_r3_host_mcxt_firstchild(cx);
            if fc != (*c).last_head {
                let mut ch = fc;
                while !ch.is_null() && ch != (*c).last_head {
                    new_children.push(ch);
                    ch = sift_r3_host_mcxt_nextchild(ch);
                }
                head_after = fc;
            }
        }
    });

    for ch in new_children {
        gained += sync_child_entry(c, ch, false, err)?;
    }
    if !head_after.is_null() {
        // SAFETY: `c` is valid.
        unsafe { (*c).last_head = head_after };
    }
    Ok(gained)
}

pub(crate) fn cache_sync_fast(err: *mut SiftErrBuf) -> Result<usize, SiftStatus> {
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
        // SAFETY: `c` is a live container slot.
        if !unsafe { (*c).cx }.is_null() {
            gained += cache_sync_container(c, err)?;
        }
    }
    CACHE.with(|cell| cell.borrow_mut().update_total());
    Ok(gained)
}

pub(crate) fn cache_reconcile(err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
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
            // SAFETY: `te` is a live entry slot.
            let cx = unsafe { (*te).cx };
            if cx.is_null() || !s.in_budget(cx) {
                detach_tracked_entry(&mut s, te);
            }
        }
        let all = s.all_containers.clone();
        let mut live: Vec<(*mut CContainerSlot, Vec<*mut c_void>, usize)> = Vec::new();
        for c in all {
            // SAFETY: `c` is live.
            unsafe {
                let cx = (*c).cx;
                if cx.is_null() {
                    continue;
                }
                if cx != s.cache_root && !s.in_budget(cx) {
                    s.tracked_bytes = s.tracked_bytes.saturating_sub((*c).last_self);
                    if release_container_slot(&mut s, c) {
                        free_list.push(c);
                    }
                    continue;
                }
                let self_b = sift_r3_host_mcxt_allocated(cx, false);
                (*c).last_self = self_b;
                let mut kids = Vec::new();
                let mut ch = sift_r3_host_mcxt_firstchild(cx);
                while !ch.is_null() {
                    kids.push(ch);
                    ch = sift_r3_host_mcxt_nextchild(ch);
                }
                (*c).last_head = sift_r3_host_mcxt_firstchild(cx);
                live.push((c, kids, self_b));
            }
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
            sum += sync_child_entry(c, ch, true, err)?;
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
