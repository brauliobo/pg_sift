pub(crate) use super::memtrack::CMemContextCallback;
use super::{PhaseVisit, sift_r3_host_phase_visit};
pub(crate) use crate::crt::host::cache_prog::{
    first_child, next_child, parent as context_parent, set_parent, sift_r3_host_cache_create_retired,
    sift_r3_host_cache_create_root, sift_r3_host_cache_create_slab, sift_r3_host_cache_slab_alloc,
    sift_r3_host_cache_step_lookup,
};
pub(crate) use crate::pg::externs::{
    sift_r3_host_cache_create_child, sift_r3_host_mcxt_allocated, sift_r3_host_mcxt_chunk_ctx,
};
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use std::collections::{HashMap, HashSet};
pub const SIFT_CACHE_MAX_KINDS: usize = 128;
pub const CACHE_MAX_CONTAINERS: usize = SIFT_CACHE_MAX_KINDS + 16;
pub const CACHE_TRIM_BYTES: usize = 256 * 1024;
pub const CACHE_IDLE_TRIM_FREE_BYTES: usize = 1024 * 1024;
pub const CACHE_UNSEEN_SYNC_COMMITS: u32 = 256;
pub use sift_pg_col::host::types::CCacheKind;

/// Non-null identity of a PostgreSQL memory context stored in the cache tracker.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct CtxPtr(NonNull<HostMemCtx>);

impl CtxPtr {
    pub(crate) fn from_ref(cx: &HostMemCtx) -> Self {
        Self(NonNull::from(cx))
    }
    pub(crate) fn new(cx: *mut HostMemCtx) -> Option<Self> {
        NonNull::new(cx).map(Self)
    }
    pub(crate) fn as_ptr(self) -> *mut HostMemCtx {
        self.0.as_ptr()
    }
    /// # Safety
    /// The PostgreSQL memory context is still live for `'a`.
    pub(crate) unsafe fn as_ref<'a>(self) -> &'a HostMemCtx {
        // SAFETY: as the caller promises.
        unsafe { self.0.as_ref() }
    }
}

/// Pinned handle to a tracked container slot (inline or slab-allocated).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct ContainerRef(NonNull<ContainerSlot>);

/// Pinned handle to a tracked entry slot (slab-allocated).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct EntryRef(NonNull<EntrySlot>);

#[derive(Debug)]
pub(crate) struct ContainerSlot {
    pub cx: Option<CtxPtr>,
    pub reset_cx: Option<CtxPtr>,
    pub parent_cx: Option<CtxPtr>,
    pub last_head: Option<CtxPtr>,
    pub last_self: usize,
    pub cb: CMemContextCallback,
    pub pending_reset: bool,
    pub is_overflow: bool,
    pub detached: bool,
    pub scan_children: bool,
    pub present: bool,
}

#[derive(Debug)]
pub(crate) struct EntrySlot {
    pub cb: CMemContextCallback,
    pub cx: Option<CtxPtr>,
    pub owner: Option<ContainerRef>,
    pub accounted: usize,
    pub detached: bool,
    pub present: bool,
    pub reset_parent: Option<CtxPtr>,
}

const fn empty_cb() -> CMemContextCallback {
    CMemContextCallback { func: None, arg: core::ptr::null_mut(), next: core::ptr::null_mut() }
}

impl ContainerSlot {
    const fn empty() -> Self {
        Self {
            cx: None,
            reset_cx: None,
            parent_cx: None,
            last_head: None,
            last_self: 0,
            cb: empty_cb(),
            pending_reset: false,
            is_overflow: false,
            detached: false,
            scan_children: false,
            present: false,
        }
    }
    /// Before the child `cx` leaves this context: a scan that would start at it starts at the next one.
    pub(crate) fn forget_head(&mut self, cx: &HostMemCtx) {
        let key = CtxPtr::from_ref(cx);
        if let Some(self_cx) = self.cx
            && self.last_head == Some(key)
        {
            // SAFETY: `cx` is the live child that leaves.
            let next = unsafe {
                (context_parent(cx).map(CtxPtr::from_ref) == Some(self_cx))
                    .then(|| next_child(cx).map(CtxPtr::from_ref))
                    .flatten()
            };
            self.last_head = next;
        }
    }
    /// Whether the children of this context must be marked now. True once.
    fn starts_scan(&mut self) -> bool {
        self.cx.is_some() && !core::mem::replace(&mut self.scan_children, true)
    }
}

impl EntrySlot {
    const fn empty() -> Self {
        Self {
            cb: empty_cb(),
            cx: None,
            owner: None,
            accounted: 0,
            detached: false,
            present: false,
            reset_parent: None,
        }
    }
}

pub(crate) struct CacheState {
    pub cache_root: Option<CtxPtr>,
    pub retired_root: Option<CtxPtr>,
    pub track_cx: Option<CtxPtr>,
    pub deleting_cx: Option<CtxPtr>,
    pub charged: Option<CtxPtr>,
    pub charged_cb: Box<CMemContextCallback>,
    pub inline_containers: Box<[ContainerSlot; CACHE_MAX_CONTAINERS]>,
    pub all_containers: Vec<ContainerRef>,
    pub container_by_cx: HashMap<CtxPtr, ContainerRef>,
    pub entry_by_cx: HashMap<CtxPtr, EntryRef>,
    pub active_entries: HashSet<EntryRef>,
    pub pending_entry_resets: Vec<EntryRef>,
    pub reserved_entry: Option<EntryRef>,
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

/// A context and those above it.
fn lineage(cx: Option<&HostMemCtx>) -> impl Iterator<Item = &HostMemCtx> {
    // SAFETY: a context lives no longer than its parent.
    core::iter::successors(cx, |&cx| unsafe { context_parent(cx) })
}

impl CacheState {
    fn new() -> Self {
        let inline_containers: Box<[ContainerSlot; CACHE_MAX_CONTAINERS]> =
            sift_pg_base::guard::boxed_array(ContainerSlot::empty);
        Self {
            cache_root: None,
            retired_root: None,
            track_cx: None,
            deleting_cx: None,
            charged: None,
            charged_cb: Box::new(empty_cb()),
            inline_containers,
            all_containers: Vec::new(),
            container_by_cx: HashMap::new(),
            entry_by_cx: HashMap::new(),
            active_entries: HashSet::new(),
            pending_entry_resets: Vec::new(),
            reserved_entry: None,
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
    pub(crate) fn container(&self, c: ContainerRef) -> &ContainerSlot {
        // SAFETY: `c` is a live inline or slab container owned by this `CacheState`.
        unsafe { c.0.as_ref() }
    }
    pub(crate) fn container_mut(&mut self, mut c: ContainerRef) -> &mut ContainerSlot {
        // SAFETY: `c` is a live inline or slab container owned by this `CacheState`, borrowed exclusively.
        unsafe { c.0.as_mut() }
    }
    pub(crate) fn entry(&self, te: EntryRef) -> &EntrySlot {
        // SAFETY: `te` is a live slab entry owned by this `CacheState`.
        unsafe { te.0.as_ref() }
    }
    pub(crate) fn entry_mut(&mut self, mut te: EntryRef) -> &mut EntrySlot {
        // SAFETY: `te` is a live slab entry owned by this `CacheState`, borrowed exclusively.
        unsafe { te.0.as_mut() }
    }
    pub(crate) fn root_slot_ref(&self) -> ContainerRef {
        ContainerRef(NonNull::from(&self.inline_containers[0]))
    }
    pub(crate) fn extra_bytes(&self) -> usize {
        unsafe {
            let charged_b = self.charged.map_or(0, |cx| sift_r3_host_mcxt_allocated(cx.as_ptr(), true));
            let track_b =
                self.track_cx.map_or(0, |cx| self.track_header + sift_r3_host_mcxt_allocated(cx.as_ptr(), false));
            charged_b + track_b
        }
    }
    pub(crate) fn update_total(&mut self) {
        self.total_bytes = self.tracked_bytes + self.extra_bytes();
    }
    pub(crate) fn apply_delta(&mut self, before: usize, after: usize) {
        sift_maint::progress_fmt::apply_cache_delta(&mut self.tracked_bytes, &mut self.unseen_room, before, after);
    }
    pub(crate) fn container_lookup(&self, cx: CtxPtr) -> Option<ContainerRef> {
        sift_r3_host_phase_visit(PhaseVisit::CacheContainerLookup as i32);
        self.container_by_cx.get(&cx).copied()
    }
    pub(crate) fn find_container(&self, cx: CtxPtr) -> Option<ContainerRef> {
        let c = self.container_lookup(cx)?;
        self.container(c).cx.is_some().then_some(c)
    }
    pub(crate) fn find_any_tracked_entry(&self, cx: CtxPtr) -> Option<EntryRef> {
        sift_r3_host_cache_step_lookup();
        sift_r3_host_phase_visit(PhaseVisit::CacheFindAnyTrackedEntry as i32);
        self.entry_by_cx.get(&cx).copied()
    }
    pub(crate) fn find_tracked_entry(&self, cx: CtxPtr) -> Option<EntryRef> {
        let te = self.find_any_tracked_entry(cx)?;
        (!self.entry(te).detached).then_some(te)
    }
    pub(crate) fn in_budget(&self, cx: Option<&HostMemCtx>) -> bool {
        let ours = [self.cache_root, self.charged];
        lineage(cx).any(|cx| ours.contains(&Some(CtxPtr::from_ref(cx))))
    }
    pub(crate) fn is_under_deleting(&self, cx: Option<&HostMemCtx>) -> bool {
        self.deleting_cx.is_some_and(|del| lineage(cx).any(|cx| CtxPtr::from_ref(cx) == del))
    }
    pub(crate) fn ancestor_tracked_entry(&self, cx: Option<&HostMemCtx>) -> Option<EntryRef> {
        lineage(cx)
            .map(CtxPtr::from_ref)
            .take_while(|&cx| Some(cx) != self.cache_root)
            .find_map(|cx| self.find_tracked_entry(cx))
    }
}

sift_pg_base::pg_backend_local! {
    pub(crate) static CACHE: RefCell<CacheState> = RefCell::new(CacheState::new());
}

#[inline]
const fn tracking_slot_size() -> usize {
    let a = core::mem::size_of::<ContainerSlot>();
    let b = core::mem::size_of::<EntrySlot>();
    let m = if a > b { a } else { b };
    (m + 7) & !7
}

fn alloc_tracking_slot<T>(init: T) -> Result<NonNull<T>, SiftError> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::CacheTrackingSlot as i32);
        let size = tracking_slot_size();
        let track_cx = match CACHE.with(|c| c.borrow().track_cx) {
            Some(cx) => cx,
            None => {
                let (cx, hdr) = sift_r3_host_cache_create_slab(size)?;
                let cx = CtxPtr::new(cx).ok_or_else(|| SiftError::invariant("slab context was null"))?;
                CACHE.with(|c| {
                    let mut s = c.borrow_mut();
                    s.track_cx = Some(cx);
                    s.track_header = hdr;
                });
                cx
            }
        };
        let ptr = sift_r3_host_cache_slab_alloc(track_cx.as_ref(), size)?.cast::<T>();
        ptr.write(init);
        CACHE.with(|c| c.borrow_mut().live_slots += 1);
        NonNull::new(ptr).ok_or_else(|| SiftError::invariant("slab alloc returned null"))
    }
}

pub(crate) fn alloc_entry_slot() -> Result<EntryRef, SiftError> {
    alloc_tracking_slot(EntrySlot::empty()).map(EntryRef)
}

pub(crate) fn free_entry_slot(slot: EntryRef) {
    CACHE.with(|c| c.borrow_mut().live_slots -= 1);
    // SAFETY: `slot` was allocated by `alloc_entry_slot` and is no longer referenced.
    unsafe { crate::pg::externs::sift_par_host_pfree(slot.0.as_ptr().cast()) };
}

fn release_tracking_entry(te: EntryRef) {
    CACHE.with(|c| {
        let mut s = c.borrow_mut();
        if let Some(cx) = s.entry(te).cx {
            s.entry_by_cx.remove(&cx);
        }
        s.active_entries.remove(&te);
    });
    free_entry_slot(te);
}

pub(crate) fn free_container(c: ContainerRef) {
    let is_overflow = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let slot = s.container_mut(c);
        if slot.is_overflow {
            true
        } else {
            *slot = ContainerSlot::empty();
            false
        }
    });
    if is_overflow {
        CACHE.with(|c| c.borrow_mut().live_slots -= 1);
        // SAFETY: overflow container was allocated by `alloc_tracking_slot`.
        unsafe { crate::pg::externs::sift_par_host_pfree(c.0.as_ptr().cast()) };
    }
}

fn unlink_container(s: &mut CacheState, c: ContainerRef) {
    sift_r3_host_phase_visit(PhaseVisit::CacheReleaseContainerSlot as i32);
    let slot = s.container(c);
    let (cx, reset_cx) = (slot.cx, slot.reset_cx);
    for key in [cx, reset_cx].into_iter().flatten() {
        s.container_by_cx.remove(&key);
    }
    s.all_containers.retain(|&p| p != c);
}

pub(crate) fn release_container_slot(s: &mut CacheState, c: ContainerRef) -> bool {
    unlink_container(s, c);
    let slot = s.container_mut(c);
    slot.detached = slot.cx.is_some();
    !slot.detached
}

pub(crate) fn detach_tracked_entry(s: &mut CacheState, te: EntryRef) {
    let entry = s.entry(te);
    if entry.detached {
        return;
    }
    let (owner, cx, accounted) = (entry.owner, entry.cx, entry.accounted);
    if let (Some(owner), Some(cx)) = (owner, cx) {
        // SAFETY: `cx` is a live memory context being detached.
        s.container_mut(owner).forget_head(unsafe { cx.as_ref() });
    }
    s.tracked_bytes = s.tracked_bytes.saturating_sub(accounted);
    s.active_entries.remove(&te);
    let entry = s.entry_mut(te);
    entry.owner = None;
    entry.accounted = 0;
    entry.detached = true;
}

pub(crate) fn resync_entry(s: &mut CacheState, te: EntryRef) -> usize {
    let (cx, before) = {
        let entry = s.entry(te);
        (entry.cx, entry.accounted)
    };
    let Some(cx) = cx else {
        return 0;
    };
    // SAFETY: `cx` is a live tracked context.
    let cur = unsafe { sift_r3_host_mcxt_allocated(cx.as_ptr(), true) };
    let gained = cur.saturating_sub(before);
    s.apply_delta(before, cur);
    s.entry_mut(te).accounted = cur;
    gained
}

unsafe extern "C" fn entry_reset_cb(arg: *mut c_void) {
    let Some(ptr) = NonNull::new(arg.cast::<EntrySlot>()) else {
        return;
    };
    let te = EntryRef(ptr);
    let mut should_release = false;
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let (detached, cx, owner, accounted) = {
            let entry = s.entry(te);
            (entry.detached, entry.cx, entry.owner, entry.accounted)
        };
        if detached {
            should_release = true;
            return;
        }
        let owner_cx = owner.and_then(|own| {
            let slot = s.container_mut(own);
            if let Some(cx) = cx {
                // SAFETY: `cx` is the context whose reset callback is running.
                slot.forget_head(unsafe { cx.as_ref() });
            }
            slot.cx
        });
        s.tracked_bytes = s.tracked_bytes.saturating_sub(accounted);
        s.update_total();
        s.active_entries.remove(&te);
        s.entry_mut(te).accounted = 0;
        // SAFETY: `cx` is the context whose reset callback is running.
        if s.is_under_deleting(cx.map(|c| unsafe { c.as_ref() })) {
            should_release = true;
        } else {
            let entry = s.entry_mut(te);
            entry.reset_parent = owner_cx;
            entry.owner = None;
            s.pending_entry_resets.push(te);
            s.has_pending_resets = true;
        }
    });
    if should_release {
        release_tracking_entry(te);
    }
}

unsafe extern "C" fn container_reset_cb(arg: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
        let Some(ptr) = NonNull::new(arg.cast::<ContainerSlot>()) else {
            return;
        };
        let c = ContainerRef(ptr);
        let mut should_free = false;
        CACHE.with(|cell| {
            let mut s = cell.borrow_mut();
            let (cx, detached, last_self) = {
                let slot = s.container(c);
                (slot.cx, slot.detached, slot.last_self)
            };
            if detached {
                should_free = true;
                return;
            }
            s.tracked_bytes = s.tracked_bytes.saturating_sub(last_self);
            s.update_total();
            if cx != s.cache_root
                && let Some(cx) = cx
            {
                // SAFETY: `cx` is the context whose reset callback is running.
                s.inline_containers[0].forget_head(unsafe { cx.as_ref() });
            }
            // SAFETY: `cx` is the context whose reset callback is running.
            if s.is_under_deleting(cx.map(|p| unsafe { p.as_ref() })) {
                if cx == s.cache_root {
                    s.cache_root = None;
                }
                unlink_container(&mut s, c);
                should_free = true;
                return;
            }
            // SAFETY: `cx` is live during its reset callback.
            let parent_cx = cx.and_then(|p| unsafe { context_parent(p.as_ref()) }.map(CtxPtr::from_ref));
            let slot = s.container_mut(c);
            slot.reset_cx = cx;
            slot.parent_cx = parent_cx;
            slot.cx = None;
            slot.last_head = None;
            slot.last_self = 0;
            slot.pending_reset = true;
            s.has_pending_resets = true;
        });
        if should_free {
            free_container(c);
        }
    })
}

unsafe fn children(cx: &HostMemCtx) -> impl Iterator<Item = &HostMemCtx> {
    core::iter::successors(unsafe { first_child(cx) }, |&child| unsafe { next_child(child) })
}

fn mark_children(s: &mut CacheState, parent: CtxPtr) {
    sift_r3_host_phase_visit(PhaseVisit::CacheMarkChildren as i32);
    // SAFETY: `parent` is a live context whose child list we walk.
    for child in unsafe { children(parent.as_ref()) }.map(CtxPtr::from_ref) {
        if let Some(c) = s.container_lookup(child) {
            let slot = s.container_mut(c);
            if slot.parent_cx == Some(parent) {
                slot.present = true;
            }
        }
        if let Some(te) = s.find_any_tracked_entry(child) {
            let entry = s.entry_mut(te);
            if entry.reset_parent == Some(parent) {
                entry.present = true;
            }
        }
    }
}

fn resolve_container_reset(s: &mut CacheState, c: ContainerRef) {
    let parent_cx = s.container(c).parent_cx;
    if let Some(parent) = parent_cx.and_then(|p| s.container_lookup(p)) {
        if s.container(parent).pending_reset {
            resolve_container_reset(s, parent);
        }
        let parent_live = {
            let pslot = s.container_mut(parent);
            if pslot.starts_scan() { pslot.cx } else { None }
        };
        if let Some(pcx) = parent_live {
            mark_children(s, pcx);
        }
    }
    let slot = s.container_mut(c);
    slot.pending_reset = false;
    if !slot.present {
        return;
    }
    slot.present = false;
    let Some(cx) = slot.reset_cx.take() else {
        return;
    };
    slot.cx = Some(cx);
    slot.parent_cx = None;
    // SAFETY: `cx` is live again after reset.
    let last_self = unsafe { sift_r3_host_mcxt_allocated(cx.as_ptr(), false) };
    slot.last_self = last_self;
    // SAFETY: `slot.cb` is pinned in place for the lifetime of the slot.
    unsafe { crate::crt::host::pg_syms::MemoryContextRegisterResetCallback(cx.as_ptr(), (&raw mut slot.cb).cast()) };
    s.tracked_bytes += last_self;
}

pub(crate) fn resolve_resets() {
    if !CACHE.with(|c| c.borrow().has_pending_resets) {
        return;
    }
    let mut to_free_containers: Vec<ContainerRef> = Vec::new();
    let mut to_free_entries: Vec<EntryRef> = Vec::new();
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        sift_r3_host_phase_visit(PhaseVisit::CacheResolvePendingResets as i32);
        s.has_pending_resets = false;
        if s.inline_containers[0].pending_reset
            && let Some(top) = s.inline_containers[0].parent_cx
        {
            mark_children(&mut s, top);
        }
        let all_snap = s.all_containers.clone();
        for c in all_snap {
            if s.container(c).pending_reset {
                resolve_container_reset(&mut s, c);
            }
        }
        let pending_entries = core::mem::take(&mut s.pending_entry_resets);
        for &te in &pending_entries {
            if let Some(c) = s.entry(te).reset_parent.and_then(|p| s.find_container(p)) {
                let live_cx = {
                    let slot = s.container_mut(c);
                    if slot.starts_scan() { slot.cx } else { None }
                };
                if let Some(cx) = live_cx {
                    mark_children(&mut s, cx);
                }
            }
        }
        let all_snap2 = s.all_containers.clone();
        for c in all_snap2 {
            let (is_gone, reset_cx) = {
                let slot = s.container_mut(c);
                slot.scan_children = false;
                (slot.cx.is_none(), slot.reset_cx)
            };
            if is_gone {
                if reset_cx == s.cache_root {
                    s.cache_root = None;
                }
                if release_container_slot(&mut s, c) {
                    to_free_containers.push(c);
                }
            }
        }
        for te in pending_entries {
            let (present, cx, reset_parent) = {
                let entry = s.entry(te);
                (entry.present, entry.cx, entry.reset_parent)
            };
            if present {
                let owner = reset_parent.and_then(|p| s.find_container(p));
                let entry = s.entry_mut(te);
                entry.present = false;
                entry.owner = owner;
                entry.reset_parent = None;
                entry.cb = CMemContextCallback {
                    func: Some(entry_reset_cb),
                    arg: te.0.as_ptr().cast(),
                    next: core::ptr::null_mut(),
                };
                let accounted = cx.map_or(0, |cx| {
                    // SAFETY: `cx` survived reset and `entry.cb` is pinned.
                    unsafe {
                        let bytes = sift_r3_host_mcxt_allocated(cx.as_ptr(), true);
                        crate::crt::host::pg_syms::MemoryContextRegisterResetCallback(
                            cx.as_ptr(),
                            (&raw mut entry.cb).cast(),
                        );
                        bytes
                    }
                });
                entry.accounted = accounted;
                s.tracked_bytes += accounted;
                s.active_entries.insert(te);
            } else {
                if let Some(cx) = cx {
                    s.entry_by_cx.remove(&cx);
                }
                s.active_entries.remove(&te);
                to_free_entries.push(te);
            }
        }
        s.update_total();
    });
    for c in to_free_containers {
        free_container(c);
    }
    for te in to_free_entries {
        free_entry_slot(te);
    }
}

pub(crate) fn register_container(cx: &HostMemCtx) -> Result<ContainerRef, SiftError> {
    let cx_ptr = CtxPtr::from_ref(cx);
    sift_r3_host_phase_visit(PhaseVisit::CacheRegisterContainer as i32);
    resolve_resets();
    if let Some(existing) = CACHE.with(|c| c.borrow().find_container(cx_ptr)) {
        return Ok(existing);
    }
    let inline_slot = CACHE.with(|cell| {
        let s = cell.borrow();
        s.inline_containers.iter().find(|c| c.cx.is_none() && !c.pending_reset).map(|c| ContainerRef(NonNull::from(c)))
    });
    let slot_ref = match inline_slot {
        Some(slot) => slot,
        None => {
            let mut slot = ContainerSlot::empty();
            slot.is_overflow = true;
            ContainerRef(alloc_tracking_slot(slot)?)
        }
    };
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `cx` is a live memory context.
        let (self_b, head) =
            unsafe { (sift_r3_host_mcxt_allocated(cx_ptr.as_ptr(), false), first_child(cx).map(CtxPtr::from_ref)) };
        let slot = s.container_mut(slot_ref);
        slot.cx = Some(cx_ptr);
        slot.last_self = self_b;
        slot.last_head = head;
        slot.cb = CMemContextCallback {
            func: Some(container_reset_cb),
            arg: slot_ref.0.as_ptr().cast(),
            next: core::ptr::null_mut(),
        };
        // SAFETY: `slot.cb` is pinned for the lifetime of the slot.
        unsafe {
            crate::crt::host::pg_syms::MemoryContextRegisterResetCallback(cx_ptr.as_ptr(), (&raw mut slot.cb).cast())
        };
        s.container_by_cx.insert(cx_ptr, slot_ref);
        s.all_containers.push(slot_ref);
        s.tracked_bytes += self_b;
    });
    Ok(slot_ref)
}

pub(crate) fn track_entry(cx: &HostMemCtx, owner: ContainerRef) -> Result<usize, SiftError> {
    let cx_ptr = CtxPtr::from_ref(cx);
    let existing = CACHE.with(|cell| {
        let s = cell.borrow();
        if s.find_container(cx_ptr).is_some() {
            return Some(None);
        }
        s.find_any_tracked_entry(cx_ptr).map(Some)
    });
    let te = match existing {
        Some(None) => return Ok(0),
        Some(Some(te)) => {
            let already_active = CACHE.with(|cell| {
                let mut s = cell.borrow_mut();
                let entry = s.entry_mut(te);
                if !entry.detached {
                    return true;
                }
                entry.detached = false;
                false
            });
            if already_active {
                return Ok(0);
            }
            te
        }
        None => {
            let reserved = CACHE.with(|cell| cell.borrow_mut().reserved_entry.take());
            let slot_ref = match reserved {
                Some(r) => r,
                None => alloc_entry_slot()?,
            };
            let cb_ptr = CACHE.with(|cell| {
                let mut s = cell.borrow_mut();
                let slot = s.entry_mut(slot_ref);
                slot.cx = Some(cx_ptr);
                slot.cb = CMemContextCallback {
                    func: Some(entry_reset_cb),
                    arg: slot_ref.0.as_ptr().cast(),
                    next: core::ptr::null_mut(),
                };
                let cb = &raw mut slot.cb;
                s.entry_by_cx.insert(cx_ptr, slot_ref);
                cb
            });
            // SAFETY: `cx` is live and `cb_ptr` is pinned in the slab slot.
            unsafe { crate::crt::host::pg_syms::MemoryContextRegisterResetCallback(cx_ptr.as_ptr(), cb_ptr.cast()) };
            slot_ref
        }
    };
    let sz = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        // SAFETY: `cx` is live.
        let sz = unsafe { sift_r3_host_mcxt_allocated(cx_ptr.as_ptr(), true) };
        let entry = s.entry_mut(te);
        entry.owner = Some(owner);
        entry.accounted = sz;
        s.tracked_bytes += sz;
        s.unseen_commits = 0;
        s.unseen_room = s.unseen_room.saturating_sub(sz);
        s.active_entries.insert(te);
        sz
    });
    Ok(sz)
}

fn sync_child_entry(c: ContainerRef, ch: &HostMemCtx, exact_sum: bool) -> Result<usize, SiftError> {
    let ch_ptr = CtxPtr::from_ref(ch);
    let fast = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.find_container(ch_ptr).is_some() {
            return Some(0);
        }
        let te = s.find_tracked_entry(ch_ptr)?;
        let old_owner = s.entry(te).owner;
        if let Some(old_owner) = old_owner
            && old_owner != c
        {
            let own = s.container_mut(old_owner);
            if own.last_head == Some(ch_ptr) {
                own.last_head = None;
            }
        }
        s.entry_mut(te).owner = Some(c);
        let v = if exact_sum {
            // SAFETY: `ch` is a live child context.
            let a = unsafe { sift_r3_host_mcxt_allocated(ch_ptr.as_ptr(), true) };
            s.entry_mut(te).accounted = a;
            a
        } else {
            resync_entry(&mut s, te)
        };
        Some(v)
    });
    if let Some(v) = fast {
        return Ok(v);
    }
    track_entry(ch, c)
}

pub(crate) fn cache_sync_container(c: ContainerRef) -> Result<usize, SiftError> {
    let mut gained = 0usize;
    let mut new_children: Vec<&HostMemCtx> = Vec::new();
    CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        let (cx, last_self, mut last_head) = {
            let slot = s.container(c);
            (slot.cx, slot.last_self, slot.last_head)
        };
        let Some(cx) = cx else {
            return;
        };
        // SAFETY: `cx` is a live container context.
        let self_b = unsafe { sift_r3_host_mcxt_allocated(cx.as_ptr(), false) };
        if self_b != last_self {
            if self_b > last_self {
                gained += self_b - last_self;
            }
            s.apply_delta(last_self, self_b);
            s.container_mut(c).last_self = self_b;
        }
        if let Some(lh) = last_head
            // SAFETY: `lh` was a child of `cx`; check whether it still is.
            && unsafe { context_parent(lh.as_ref()) }.map(CtxPtr::from_ref) != Some(cx)
        {
            if let Some(moved) = s.find_tracked_entry(lh) {
                // SAFETY: `moved.cx` is a live tracked context.
                let still_in = s.entry(moved).cx.is_some_and(|mcx| s.in_budget(Some(unsafe { mcx.as_ref() })));
                if !still_in {
                    detach_tracked_entry(&mut s, moved);
                }
            }
            s.container_mut(c).last_head = None;
            last_head = None;
        }
        // SAFETY: `cx` is live; walk newly added children up to `last_head`.
        new_children.extend(unsafe { children(cx.as_ref()) }.take_while(|&ch| Some(CtxPtr::from_ref(ch)) != last_head));
    });
    let head_after = new_children.first().copied().map(CtxPtr::from_ref);
    for ch in new_children {
        gained += sync_child_entry(c, ch, false)?;
    }
    if head_after.is_some() {
        CACHE.with(|cell| cell.borrow_mut().container_mut(c).last_head = head_after);
    }
    Ok(gained)
}

pub(crate) fn cache_sync_fast() -> Result<usize, SiftError> {
    resolve_resets();
    let containers = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.cache_root.is_none() {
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
        if CACHE.with(|cell| cell.borrow().container(c).cx.is_some()) {
            gained += cache_sync_container(c)?;
        }
    }
    CACHE.with(|cell| cell.borrow_mut().update_total());
    Ok(gained)
}

pub(crate) fn cache_reconcile() -> Result<(), SiftError> {
    resolve_resets();
    let mut free_list: Vec<ContainerRef> = Vec::new();
    let work = CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.cache_root.is_none() {
            s.tracked_bytes = 0;
            s.unseen_room = 0;
            s.unseen_commits = 0;
            s.update_total();
            return None;
        }
        let entries: Vec<EntryRef> = s.active_entries.iter().copied().collect();
        for te in entries {
            let cx = s.entry(te).cx;
            // SAFETY: active entries point to live contexts.
            if cx.is_none_or(|p| !s.in_budget(Some(unsafe { p.as_ref() }))) {
                detach_tracked_entry(&mut s, te);
            }
        }
        let all = s.all_containers.clone();
        let mut live: Vec<(ContainerRef, Vec<&HostMemCtx>, usize)> = Vec::new();
        for c in all {
            let (cx, last_self) = {
                let slot = s.container(c);
                (slot.cx, slot.last_self)
            };
            let Some(cx) = cx else {
                continue;
            };
            // SAFETY: `cx` is a live container context.
            if Some(cx) != s.cache_root && !s.in_budget(Some(unsafe { cx.as_ref() })) {
                s.tracked_bytes = s.tracked_bytes.saturating_sub(last_self);
                if release_container_slot(&mut s, c) {
                    free_list.push(c);
                }
                continue;
            }
            // SAFETY: `cx` is live; collect its current children and self bytes.
            let (self_b, head, kids) = unsafe {
                let self_b = sift_r3_host_mcxt_allocated(cx.as_ptr(), false);
                let kids: Vec<_> = children(cx.as_ref()).collect();
                (self_b, kids.first().copied().map(CtxPtr::from_ref), kids)
            };
            let slot = s.container_mut(c);
            slot.last_self = self_b;
            slot.last_head = head;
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
