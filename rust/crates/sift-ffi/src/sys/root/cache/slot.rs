//! Pinned backend cache slots and context-bound registry replacing `src/core/cache_slot.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::HostMemCtx;

use crate::sys::root::cache::lru::{
    DListHead, DListNode, HASH_ENTER, HASH_FIND, HASH_REMOVE, dlist_delete, dlist_head_node,
    dlist_init, dlist_is_empty, dlist_push_head, dlist_push_tail, sift_flip7_cache_destroy_hash,
    sift_flip7_cache_tick, sift_flip7_hash_create, sift_flip7_hash_search,
};
use crate::sys::root::host_alloc_in;

/// Testing counter tracking victim inspections (`src/core/cache_slot.h`).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_victim_visits: AtomicU64 = AtomicU64::new(0);

/// Two-queue pinned/eligible LRU (`src/core/cache_lru.h` `SiftPinLru`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftPinLru {
    pub eligible: DListHead,
    pub held: DListHead,
}

/// Header embedded at offset 0 of every pinned cache slot (`SiftCacheSlot`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCacheSlot {
    pub node: DListNode,
    pub cx: *mut HostMemCtx,
    pub used: u64,
    pub pins: u32,
    pub in_use: bool,
    pub stale: bool,
}

/// Fixed-array pinned backend cache (`SiftPinCache`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftPinCache {
    pub slots: *mut c_void,
    pub stride: usize,
    pub n: c_int,
    pub release: Option<unsafe extern "C" fn(*mut SiftCacheSlot)>,
    pub lru: SiftPinLru,
}

/// PostgreSQL `MemoryContextCallback` layout (`func`, `arg`, `next`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PgMemCtxCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut PgMemCtxCallback,
}

/// Pin handle registered on a reader's `MemoryContext` (`SiftCachePin`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCachePin {
    pub cb: PgMemCtxCallback,
    pub release: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
}

#[repr(C)]
struct SiftSlotPin {
    pin: SiftCachePin,
    cache: *mut SiftPinCache,
    slot: *mut SiftCacheSlot,
}

/// Shadowing context-bound key registry (`SiftRegistry`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftRegistry {
    pub table: *mut c_void,
    pub offset: usize,
}

/// Intrusive binding link (`SiftRegistryLink`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftRegistryLink {
    pub node: DListNode,
    pub value: *mut c_void,
}

use crate::r3_core_ffi::core_entry_pg_ops::{
    flip7_cache_cx_bytes as sift_flip7_cache_cx_bytes,
    flip7_cache_delete_context as sift_flip7_cache_delete_context,
    flip7_cache_root_context as sift_flip7_cache_root_context,
    flip7_hash_num_entries as sift_flip7_hash_num_entries,
    flip7_mcxt_register_cb as sift_flip7_mcxt_register_cb,
    flip7_phase_visit_registry_add as sift_flip7_phase_visit_registry_add,
};

#[inline]
unsafe fn slot_at(c: &SiftPinCache, i: c_int) -> *mut SiftCacheSlot {
    // SAFETY: `i` is within `0..c.n` and `c.slots` has `c.n * c.stride` bytes.
    unsafe { c.slots.cast::<u8>().add((i as usize) * c.stride) }.cast::<SiftCacheSlot>()
}

#[inline]
unsafe fn lru_add(q: *mut SiftPinLru, node: *mut DListNode, held: bool) {
    // SAFETY: `q` and `node` are valid writable pointers.
    unsafe {
        let target = if held {
            ptr::addr_of_mut!((*q).held)
        } else {
            ptr::addr_of_mut!((*q).eligible)
        };
        dlist_push_tail(target, node);
    }
}

#[inline]
unsafe fn lru_move(q: *mut SiftPinLru, node: *mut DListNode, held: bool) {
    // SAFETY: `node` is linked and `q` is valid.
    unsafe {
        dlist_delete(node);
        lru_add(q, node, held);
    }
}

unsafe extern "C" fn release_slot(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to a live `SiftSlotPin`.
    let pin = unsafe { &mut *arg.cast::<SiftSlotPin>() };
    // SAFETY: `pin.slot` points to a valid `SiftCacheSlot`.
    let s = unsafe { &mut *pin.slot };
    if s.pins == 0 {
        return;
    }
    s.pins -= 1;
    if s.pins == 0 {
        if s.stale {
            // SAFETY: drops stale slot once last pin is gone.
            unsafe { sift_pin_cache_drop(pin.cache, pin.slot) };
        } else {
            // SAFETY: moves unpinned live slot back to eligible queue.
            unsafe { sift_pin_cache_touch(pin.cache, pin.slot) };
        }
    }
}

unsafe extern "C" fn pin_gone(arg: *mut c_void) {
    // SAFETY: `arg` points to a valid `SiftCachePin`.
    unsafe { sift_pin_cache_unpin(arg.cast::<SiftCachePin>()) };
}

/// Drops slot `s` from `c`, or marks it stale if currently pinned.
///
/// # Safety
/// `c` and `s` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_drop(c: *mut SiftPinCache, s: *mut SiftCacheSlot) {
    if c.is_null() || s.is_null() {
        return;
    }
    // SAFETY: caller guarantees `c` and `s` are valid.
    let cache = unsafe { &mut *c };
    // SAFETY: caller guarantees `s` is valid.
    let slot = unsafe { &mut *s };
    if !slot.in_use {
        return;
    }
    if slot.pins > 0 {
        slot.stale = true;
        return;
    }
    // SAFETY: `slot.node` is linked in `cache.lru`.
    unsafe { dlist_delete(ptr::addr_of_mut!(slot.node)) };
    if let Some(release) = cache.release {
        // SAFETY: invokes custom slot release callback.
        unsafe { release(s) };
        return;
    }
    if !slot.cx.is_null() {
        // SAFETY: deletes slot's owned memory context.
        unsafe { sift_flip7_cache_delete_context(slot.cx) };
    }
    // SAFETY: zeroes the entire slot entry of `cache.stride` bytes.
    unsafe { ptr::write_bytes(s.cast::<u8>(), 0, cache.stride) };
}

/// Returns the least recently used unpinned slot of `c`, or null.
///
/// # Safety
/// `c` must be a valid `SiftPinCache`.
pub unsafe extern "C" fn sift_pin_cache_victim(c: *mut SiftPinCache) -> *mut SiftCacheSlot {
    #[cfg(feature = "testing")]
    {
        sift_test_victim_visits.fetch_add(1, Ordering::Relaxed);
    }
    if c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `c` is valid; `node` is at offset 0 of `SiftCacheSlot`.
    unsafe {
        let elig = ptr::addr_of_mut!((*c).lru.eligible);
        if dlist_is_empty(elig) {
            ptr::null_mut()
        } else {
            dlist_head_node(elig).cast::<SiftCacheSlot>()
        }
    }
}

/// Returns the tick of the oldest unpinned slot in `ctx`, or `u64::MAX`.
///
/// # Safety
/// `ctx` must point to a valid `SiftPinCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_oldest(ctx: *mut c_void) -> u64 {
    // SAFETY: `ctx` is `*mut SiftPinCache`.
    let s = unsafe { sift_pin_cache_victim(ctx.cast::<SiftPinCache>()) };
    if s.is_null() {
        u64::MAX
    } else {
        // SAFETY: `s` is non-null and valid.
        unsafe { (*s).used }
    }
}

/// Evicts one unpinned victim from `ctx`.
///
/// # Safety
/// `ctx` must point to a valid `SiftPinCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_evict_one(ctx: *mut c_void) -> bool {
    let c = ctx.cast::<SiftPinCache>();
    // SAFETY: `c` is a valid `SiftPinCache`.
    let s = unsafe { sift_pin_cache_victim(c) };
    if !s.is_null() {
        // SAFETY: drops victim slot.
        unsafe { sift_pin_cache_drop(c, s) };
        true
    } else {
        false
    }
}

/// Drops all slots in `ctx`.
///
/// # Safety
/// `ctx` must point to a valid `SiftPinCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_drop_all(ctx: *mut c_void) {
    let c = ctx.cast::<SiftPinCache>();
    if c.is_null() {
        return;
    }
    // SAFETY: `c` is valid.
    let n = unsafe { (*c).n };
    for i in 0..n {
        // SAFETY: `i < n` and `c` is valid.
        unsafe {
            let s = slot_at(&*c, i);
            sift_pin_cache_drop(c, s);
        }
    }
}

/// Drops every in-use slot in `c` for which `hit(s, arg)` returns true.
///
/// # Safety
/// `c` must be a valid `SiftPinCache` and `hit` must be a valid predicate callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_drop_if(
    c: *mut SiftPinCache,
    hit: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    arg: *const c_void,
) {
    if c.is_null() {
        return;
    }
    // SAFETY: `c` is valid.
    let n = unsafe { (*c).n };
    for i in 0..n {
        // SAFETY: `i < n`.
        let s = unsafe { slot_at(&*c, i) };
        // SAFETY: `s` is valid.
        if unsafe { (*s).in_use && hit(s, arg) } {
            // SAFETY: drops matching slot.
            unsafe { sift_pin_cache_drop(c, s) };
        }
    }
}

/// Sums allocated bytes across all slots of `ctx`.
///
/// # Safety
/// `ctx` must point to a valid `SiftPinCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_bytes(ctx: *mut c_void) -> usize {
    let c = ctx.cast::<SiftPinCache>();
    if c.is_null() {
        return 0;
    }
    // SAFETY: `c` is valid.
    let cache = unsafe { &*c };
    let mut bytes = 0usize;
    for i in 0..cache.n {
        // SAFETY: `i < cache.n`.
        let cx = unsafe { (*slot_at(cache, i)).cx };
        // SAFETY: `sift_flip7_cache_cx_bytes` handles null safely.
        bytes = bytes.wrapping_add(unsafe { sift_flip7_cache_cx_bytes(cx) });
    }
    bytes
}

/// Claims a vacant slot from `c`, evicting the oldest unpinned victim if full.
///
/// # Safety
/// `c` must be a valid `SiftPinCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_claim(c: *mut SiftPinCache) -> *mut SiftCacheSlot {
    if c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `c` is valid.
    let n = unsafe { (*c).n };
    for i in 0..n {
        // SAFETY: `i < n`.
        let s = unsafe { slot_at(&*c, i) };
        // SAFETY: `s` is valid.
        if unsafe { !(*s).in_use } {
            return s;
        }
    }
    // SAFETY: finds and drops oldest unpinned victim.
    let s = unsafe { sift_pin_cache_victim(c) };
    if !s.is_null() {
        // SAFETY: `s` is valid.
        unsafe { sift_pin_cache_drop(c, s) };
    }
    s
}

/// Drops any existing entries matching `same(s, key)` and claims a vacant slot.
///
/// # Safety
/// `c` must be valid and `same` must be a valid predicate callback.
pub unsafe extern "C" fn sift_pin_cache_replace(
    c: *mut SiftPinCache,
    same: unsafe extern "C" fn(*const SiftCacheSlot, *const c_void) -> bool,
    key: *const c_void,
) -> *mut SiftCacheSlot {
    // SAFETY: delegates to `sift_pin_cache_drop_if` and `sift_pin_cache_claim`.
    unsafe {
        sift_pin_cache_drop_if(c, same, key);
        sift_pin_cache_claim(c)
    }
}

/// Updates `s.used` and moves `s` to the tail of its LRU queue.
///
/// # Safety
/// `c` and `s` must be valid pointers.
pub unsafe extern "C" fn sift_pin_cache_touch(c: *mut SiftPinCache, s: *mut SiftCacheSlot) {
    if c.is_null() || s.is_null() {
        return;
    }
    // SAFETY: `c` and `s` are valid.
    unsafe {
        (*s).used = sift_flip7_cache_tick();
        lru_move(
            ptr::addr_of_mut!((*c).lru),
            ptr::addr_of_mut!((*s).node),
            (*s).pins != 0,
        );
    }
}

/// Initializes a freshly claimed slot `s` as in-use with context `cx`.
///
/// # Safety
/// `c` and `s` must be valid pointers; `cx` must be null or a valid `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_fill(
    c: *mut SiftPinCache,
    s: *mut SiftCacheSlot,
    cx: *mut HostMemCtx,
) {
    if c.is_null() || s.is_null() {
        return;
    }
    // SAFETY: `c` and `s` are valid.
    unsafe {
        *s = SiftCacheSlot {
            node: DListNode {
                prev: ptr::null_mut(),
                next: ptr::null_mut(),
            },
            cx,
            used: sift_flip7_cache_tick(),
            pins: 0,
            in_use: true,
            stale: false,
        };
        lru_add(
            ptr::addr_of_mut!((*c).lru),
            ptr::addr_of_mut!((*s).node),
            false,
        );
    }
}

/// Registers a `SiftCachePin` reset callback on `reader`.
///
/// # Safety
/// `pin` and `reader` must be valid pointers.
pub(crate) unsafe fn sift_cache_pin_register(
    pin: *mut SiftCachePin,
    reader: *mut HostMemCtx,
    release: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
) {
    if pin.is_null() {
        return;
    }
    // SAFETY: initializes `pin` and registers PG reset callback.
    unsafe {
        (*pin).release = release;
        (*pin).arg = arg;
        sift_flip7_mcxt_register_cb(reader, ptr::addr_of_mut!((*pin).cb), pin_gone, pin.cast());
    }
}

/// Pins slot `s` to `reader`'s `MemoryContext`.
///
/// # Safety
/// `c`, `s`, and `reader` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_pin(
    c: *mut SiftPinCache,
    s: *mut SiftCacheSlot,
    reader: *mut HostMemCtx,
) -> *mut SiftCachePin {
    // SAFETY: allocates `SiftSlotPin` in `reader`.
    let pin = unsafe {
        host_alloc_in(
            reader,
            size_of::<SiftSlotPin>(),
            align_of::<SiftSlotPin>(),
            true,
        )
    }
    .cast::<SiftSlotPin>();
    if pin.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `pin`, `c`, and `s` are valid.
    unsafe {
        (*pin).cache = c;
        (*pin).slot = s;
        sift_cache_pin_register(
            ptr::addr_of_mut!((*pin).pin),
            reader,
            Some(release_slot),
            pin.cast(),
        );
        (*s).pins += 1;
        sift_pin_cache_touch(c, s);
        ptr::addr_of_mut!((*pin).pin)
    }
}

/// Unpins `pin` idempotently.
///
/// # Safety
/// `pin` must be null or a valid `SiftCachePin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_cache_unpin(pin: *mut SiftCachePin) {
    // SAFETY: caller guarantees `pin` is null or valid.
    let Some(p) = (unsafe { pin.as_mut() }) else {
        return;
    };
    if let Some(release) = p.release.take() {
        // SAFETY: invokes registered release callback once.
        unsafe { release(p.arg) };
    }
}

#[inline]
unsafe fn bindings(reg: &SiftRegistry, entry: *mut c_void) -> *mut DListHead {
    // SAFETY: `reg.offset` is `MAXALIGN(keysize)` inside the hash table entry.
    unsafe { entry.cast::<u8>().add(reg.offset) }.cast::<DListHead>()
}

/// Adds a shadowing binding `(key -> value)` linked via `link` to `reg`.
///
/// # Safety
/// `reg`, `key`, and `link` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_registry_add(
    reg: *mut SiftRegistry,
    key: *const c_void,
    keysize: usize,
    link: *mut SiftRegistryLink,
    value: *mut c_void,
) {
    // SAFETY: infallible bounds-phase visit hook.
    unsafe { sift_flip7_phase_visit_registry_add() };
    // SAFETY: caller guarantees `reg` and `link` are valid.
    let Some(reg) = (unsafe { reg.as_mut() }) else {
        return;
    };
    if key.is_null() || link.is_null() {
        return;
    }
    if reg.table.is_null() {
        let aligned = (keysize + 7) & !7;
        reg.offset = aligned;
        let entrysize = aligned + size_of::<DListHead>();
        // SAFETY: creates hash table in `sift_cache_root_context()` inside `PG_TRY`.
        let root = unsafe { sift_flip7_cache_root_context() };
        let name = c"sift context bindings".as_ptr() as *const c_char;
        // SAFETY: creates PG HTAB inside `PG_TRY`.
        reg.table = unsafe { sift_flip7_hash_create(name, 16, keysize, entrysize, root) };
        if reg.table.is_null() {
            return;
        }
    }
    let mut found = false;
    // SAFETY: enters key into `reg.table` inside `PG_TRY`.
    let entry = unsafe { sift_flip7_hash_search(reg.table, key, HASH_ENTER, &mut found) };
    if entry.is_null() {
        return;
    }
    // SAFETY: `entry` and `link` are valid.
    unsafe {
        let head = bindings(reg, entry);
        if !found {
            dlist_init(head);
        }
        (*link).value = value;
        dlist_push_head(head, ptr::addr_of_mut!((*link).node));
    }
}

/// Finds the newest binding for `key` in `reg`.
///
/// # Safety
/// `reg` and `key` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_registry_find(
    reg: *mut SiftRegistry,
    key: *const c_void,
) -> *mut c_void {
    // SAFETY: caller guarantees `reg` is valid.
    let Some(reg) = (unsafe { reg.as_ref() }) else {
        return ptr::null_mut();
    };
    if reg.table.is_null() || key.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: looks up `key` inside `PG_TRY`.
    let entry = unsafe { sift_flip7_hash_search(reg.table, key, HASH_FIND, ptr::null_mut()) };
    if entry.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `entry` has at least one `SiftRegistryLink` (where `node` is at offset 0).
    unsafe {
        let head = bindings(reg, entry);
        let first = dlist_head_node(head).cast::<SiftRegistryLink>();
        (*first).value
    }
}

/// Removes binding `link` for `key` from `reg`, destroying the table when empty.
///
/// # Safety
/// `reg`, `key`, and `link` must be valid pointers with `link` currently in `reg`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_registry_remove(
    reg: *mut SiftRegistry,
    key: *const c_void,
    link: *mut SiftRegistryLink,
) {
    // SAFETY: caller guarantees `reg` and `link` are valid.
    let Some(reg) = (unsafe { reg.as_mut() }) else {
        return;
    };
    if reg.table.is_null() || link.is_null() {
        return;
    }
    // SAFETY: `link` is linked in a circular `dlist_head`.
    unsafe {
        let last = core::ptr::eq((*link).node.next, (*link).node.prev);
        dlist_delete(ptr::addr_of_mut!((*link).node));
        if last {
            sift_flip7_hash_search(reg.table, key, HASH_REMOVE, ptr::null_mut());
            if sift_flip7_hash_num_entries(reg.table) == 0 {
                sift_flip7_cache_destroy_hash(reg.table);
                reg.table = ptr::null_mut();
            }
        }
    }
}
