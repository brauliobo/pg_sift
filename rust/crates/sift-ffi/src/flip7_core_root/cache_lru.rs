//! Keyed LRU backend cache replacing `src/core/cache_lru.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;

/// Intrusive doubly-linked list node matching PostgreSQL `dlist_node`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DListNode {
    pub prev: *mut DListNode,
    pub next: *mut DListNode,
}

/// Intrusive doubly-linked list head matching PostgreSQL `dlist_head`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DListHead {
    pub head: DListNode,
}

/// Intrusive LRU node embedded inside cached entries (`SiftCacheLruNode`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftCacheLruNode {
    pub lru: DListNode,
    pub used: u64,
}

/// Keyed LRU backend cache (`src/core/cache_lru.h` `SiftCacheLru`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCacheLru {
    pub name: *const c_char,
    pub htab_name: *const c_char,
    pub keysize: usize,
    pub entrysize: usize,
    pub node_off: usize,
    pub drop_fn: Option<unsafe extern "C" fn(*mut c_void)>,
    pub hold_in_xact: bool,
    pub kind: *const c_void,
    pub cx: *mut HostMemCtx,
    pub htab: *mut c_void,
    pub lru: DListHead,
}

pub(super) const HASH_FIND: c_int = 0;
pub(super) const HASH_ENTER: c_int = 1;
pub(super) const HASH_REMOVE: c_int = 2;

pub(super) use crate::r3_core_ffi::core_entry_pg_ops::{
    flip7_cache_create_context as sift_flip7_cache_create_context,
    flip7_cache_destroy_hash as sift_flip7_cache_destroy_hash,
    flip7_cache_register as sift_flip7_cache_register, flip7_cache_tick as sift_flip7_cache_tick,
    flip7_cache_used_in_xact as sift_flip7_cache_used_in_xact,
    flip7_hash_create as sift_flip7_hash_create, flip7_hash_search as sift_flip7_hash_search,
};

#[inline]
pub(super) unsafe fn dlist_init(head: *mut DListHead) {
    // SAFETY: `head` is valid and writable.
    unsafe {
        let h = ptr::addr_of_mut!((*head).head);
        (*h).next = h;
        (*h).prev = h;
    }
}

#[inline]
pub(super) unsafe fn dlist_is_empty(head: *const DListHead) -> bool {
    // SAFETY: `head` is readable.
    unsafe {
        let h = ptr::addr_of!((*head).head);
        let next = (*h).next;
        next.is_null() || core::ptr::eq(next, h)
    }
}

#[inline]
pub(super) unsafe fn dlist_push_tail(head: *mut DListHead, node: *mut DListNode) {
    // SAFETY: `head` and `node` are valid writable pointers.
    unsafe {
        let h = ptr::addr_of_mut!((*head).head);
        if (*h).next.is_null() {
            dlist_init(head);
        }
        (*node).next = h;
        (*node).prev = (*h).prev;
        (*(*h).prev).next = node;
        (*h).prev = node;
    }
}

#[inline]
pub(super) unsafe fn dlist_push_head(head: *mut DListHead, node: *mut DListNode) {
    // SAFETY: `head` and `node` are valid writable pointers.
    unsafe {
        let h = ptr::addr_of_mut!((*head).head);
        if (*h).next.is_null() {
            dlist_init(head);
        }
        (*node).next = (*h).next;
        (*node).prev = h;
        (*(*h).next).prev = node;
        (*h).next = node;
    }
}

#[inline]
pub(super) unsafe fn dlist_delete(node: *mut DListNode) {
    // SAFETY: `node` is linked in a circular `dlist_head`.
    unsafe {
        (*(*node).prev).next = (*node).next;
        (*(*node).next).prev = (*node).prev;
    }
}

#[inline]
pub(super) unsafe fn dlist_move_tail(head: *mut DListHead, node: *mut DListNode) {
    // SAFETY: `node` is linked and `head` is valid.
    unsafe {
        dlist_delete(node);
        dlist_push_tail(head, node);
    }
}

#[inline]
pub(super) unsafe fn dlist_head_node(head: *mut DListHead) -> *mut DListNode {
    // SAFETY: caller verified list is non-empty.
    unsafe { (*head).head.next }
}

#[inline]
unsafe fn node_of(c: &SiftCacheLru, entry: *mut c_void) -> *mut SiftCacheLruNode {
    // SAFETY: `c.node_off` is offset of `SiftCacheLruNode` within entry.
    unsafe { entry.cast::<u8>().add(c.node_off) }.cast::<SiftCacheLruNode>()
}

#[inline]
unsafe fn entry_of(c: &SiftCacheLru, n: *mut DListNode) -> *mut c_void {
    // `lru` is at offset 0 of `SiftCacheLruNode`.
    // SAFETY: `n` is the `lru` field inside an entry at offset `c.node_off`.
    unsafe { n.cast::<u8>().sub(c.node_off) }.cast::<c_void>()
}

unsafe fn lru_victim(c: &mut SiftCacheLru) -> *mut c_void {
    // SAFETY: `c.lru` is a valid `DListHead`.
    if c.htab.is_null() || unsafe { dlist_is_empty(&c.lru) } {
        return ptr::null_mut();
    }
    // SAFETY: list is non-empty.
    let head_node = unsafe { dlist_head_node(&mut c.lru) };
    // SAFETY: `head_node` is linked in `c.lru`.
    let entry = unsafe { entry_of(c, head_node) };
    // SAFETY: `entry` is a valid cache entry.
    let used = unsafe { (*node_of(c, entry)).used };
    // SAFETY: `sift_flip7_cache_used_in_xact` is infallible.
    if c.hold_in_xact && unsafe { sift_flip7_cache_used_in_xact(used) } {
        ptr::null_mut()
    } else {
        entry
    }
}

/// Looks up `key` in `c`.
///
/// # Safety
/// `c` and `key` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_find(
    c: *mut SiftCacheLru,
    key: *const c_void,
) -> *mut c_void {
    // SAFETY: caller guarantees `c` is valid.
    let Some(c) = (unsafe { c.as_mut() }) else {
        return ptr::null_mut();
    };
    if c.htab.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `sift_flip7_hash_search` wraps `hash_search` in `PG_TRY`.
        unsafe { sift_flip7_hash_search(c.htab, key, HASH_FIND, ptr::null_mut()) }
    }
}

/// Marks `entry` as most recently used.
///
/// # Safety
/// `c` and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_touch(c: *mut SiftCacheLru, entry: *mut c_void) {
    // SAFETY: caller guarantees `c` and `entry` are valid.
    let Some(c) = (unsafe { c.as_mut() }) else {
        return;
    };
    if entry.is_null() {
        return;
    }
    // SAFETY: `entry` belongs to `c`.
    let n = unsafe { node_of(c, entry) };
    // SAFETY: `sift_flip7_cache_tick` is infallible and `n` is linked in `c.lru`.
    unsafe {
        (*n).used = sift_flip7_cache_tick();
        dlist_move_tail(&mut c.lru, ptr::addr_of_mut!((*n).lru));
    }
}

/// Returns (creating on first use) the memory context owned by `c`.
///
/// # Safety
/// `c` must be a valid `SiftCacheLru`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_context(c: *mut SiftCacheLru) -> *mut HostMemCtx {
    // SAFETY: caller guarantees `c` is valid.
    let Some(c) = (unsafe { c.as_mut() }) else {
        return ptr::null_mut();
    };
    if c.cx.is_null() {
        // SAFETY: `sift_flip7_cache_create_context` wraps context creation in `PG_TRY`.
        c.cx = unsafe { sift_flip7_cache_create_context(c.name) };
        // SAFETY: initializes empty circular list and registers cache kind.
        unsafe {
            dlist_init(&mut c.lru);
            sift_flip7_cache_register(c.kind);
        }
    }
    c.cx
}

/// Inserts or replaces an entry for `key`, placing it at the tail of `c.lru`.
///
/// # Safety
/// `c` and `key` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_enter(
    c: *mut SiftCacheLru,
    key: *const c_void,
) -> *mut c_void {
    // SAFETY: caller guarantees `c` is valid.
    let Some(c) = (unsafe { c.as_mut() }) else {
        return ptr::null_mut();
    };
    if c.htab.is_null() {
        // SAFETY: ensures context exists.
        let hcxt = unsafe { sift_cache_lru_context(c) };
        let hname = if c.htab_name.is_null() {
            c.name
        } else {
            c.htab_name
        };
        // SAFETY: `sift_flip7_hash_create` wraps `hash_create` in `PG_TRY`.
        c.htab = unsafe { sift_flip7_hash_create(hname, 16, c.keysize, c.entrysize, hcxt) };
        if c.htab.is_null() {
            return ptr::null_mut();
        }
    }
    let mut found = false;
    // SAFETY: `sift_flip7_hash_search` wraps `hash_search` in `PG_TRY`.
    let entry = unsafe { sift_flip7_hash_search(c.htab, key, HASH_ENTER, &mut found) };
    if entry.is_null() {
        return ptr::null_mut();
    }
    if found {
        if let Some(drop_fn) = c.drop_fn {
            // SAFETY: drops previous payload owned by `entry`.
            unsafe { drop_fn(entry) };
        }
        // SAFETY: unlinks existing node from `c.lru`.
        unsafe { dlist_delete(ptr::addr_of_mut!((*node_of(c, entry)).lru)) };
    }
    if c.entrysize > c.keysize {
        // SAFETY: zeroes non-key suffix of `entry`.
        unsafe {
            ptr::write_bytes(
                entry.cast::<u8>().add(c.keysize),
                0,
                c.entrysize - c.keysize,
            );
        }
    }
    // SAFETY: links `entry` at tail of `c.lru` and stamps tick.
    unsafe {
        let n = node_of(c, entry);
        dlist_push_tail(&mut c.lru, ptr::addr_of_mut!((*n).lru));
        (*n).used = sift_flip7_cache_tick();
    }
    entry
}

/// Drops and removes `entry` from `c`, destroying the hash table when empty.
///
/// # Safety
/// `c` and `entry` must be valid pointers with `entry` currently in `c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_remove(c: *mut SiftCacheLru, entry: *mut c_void) {
    // SAFETY: caller guarantees `c` and `entry` are valid.
    let Some(c) = (unsafe { c.as_mut() }) else {
        return;
    };
    if entry.is_null() {
        return;
    }
    if let Some(drop_fn) = c.drop_fn {
        // SAFETY: drops payload owned by `entry`.
        unsafe { drop_fn(entry) };
    }
    // SAFETY: unlinks `entry` and removes it from `c.htab`.
    unsafe {
        dlist_delete(ptr::addr_of_mut!((*node_of(c, entry)).lru));
        sift_flip7_hash_search(c.htab, entry, HASH_REMOVE, ptr::null_mut());
        if dlist_is_empty(&c.lru) {
            sift_flip7_cache_destroy_hash(c.htab);
            c.htab = ptr::null_mut();
        }
    }
}

/// Returns the tick of the oldest evictable entry in `ctx`, or `u64::MAX`.
///
/// # Safety
/// `ctx` must point to a valid `SiftCacheLru`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_oldest(ctx: *mut c_void) -> u64 {
    // SAFETY: `ctx` is a `*mut SiftCacheLru`.
    let Some(c) = (unsafe { ctx.cast::<SiftCacheLru>().as_mut() }) else {
        return u64::MAX;
    };
    // SAFETY: finds oldest evictable entry.
    let entry = unsafe { lru_victim(c) };
    if entry.is_null() {
        u64::MAX
    } else {
        // SAFETY: `entry` is valid.
        unsafe { (*node_of(c, entry)).used }
    }
}

/// Evicts the oldest evictable entry from `ctx`.
///
/// # Safety
/// `ctx` must point to a valid `SiftCacheLru`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_evict(ctx: *mut c_void) -> bool {
    // SAFETY: `ctx` is a `*mut SiftCacheLru`.
    let Some(c) = (unsafe { ctx.cast::<SiftCacheLru>().as_mut() }) else {
        return false;
    };
    // SAFETY: finds oldest evictable entry.
    let entry = unsafe { lru_victim(c) };
    if entry.is_null() {
        return false;
    }
    // SAFETY: removes `entry` from `c`.
    unsafe { sift_cache_lru_remove(c, entry) };
    true
}

/// Evicts every evictable entry from `ctx`.
///
/// # Safety
/// `ctx` must point to a valid `SiftCacheLru`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_clear(ctx: *mut c_void) {
    // SAFETY: iterates eviction until none remain.
    while unsafe { sift_cache_lru_evict(ctx) } {}
}
