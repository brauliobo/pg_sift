use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_pg_agg_abi::sys::root_cache_lru::{
    DListHead, DListNode, SiftCacheLru, SiftCacheLruNode,
};
pub(super) const HASH_FIND: c_int = 0;
pub(super) const HASH_ENTER: c_int = 1;
pub(super) const HASH_REMOVE: c_int = 2;
pub(super) use crate::crt::entry::{
    cache_create_context, cache_destroy_hash, hash_create, hash_search,
};
#[inline]
pub(super) unsafe fn dlist_init(head: *mut DListHead) {
    unsafe {
        let h = ptr::addr_of_mut!((*head).head);
        (*h).next = h;
        (*h).prev = h;
    }
}
#[inline]
pub(super) unsafe fn dlist_is_empty(head: *const DListHead) -> bool {
    unsafe {
        let h = ptr::addr_of!((*head).head);
        let next = (*h).next;
        next.is_null() || core::ptr::eq(next, h)
    }
}
#[inline]
pub(super) unsafe fn dlist_push_tail(head: *mut DListHead, node: *mut DListNode) {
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
pub(super) unsafe fn dlist_delete(node: *mut DListNode) {
    unsafe {
        (*(*node).prev).next = (*node).next;
        (*(*node).next).prev = (*node).prev;
    }
}
#[inline]
pub(super) unsafe fn dlist_move_tail(head: &mut DListHead, node: *mut DListNode) {
    unsafe {
        dlist_delete(node);
        dlist_push_tail(head, node);
    }
}
#[inline]
pub(super) unsafe fn dlist_head_node(head: *mut DListHead) -> *mut DListNode {
    unsafe { (*head).head.next }
}
#[inline]
unsafe fn node_of(c: &SiftCacheLru, entry: *mut c_void) -> *mut SiftCacheLruNode {
    unsafe { entry.cast::<u8>().add(c.node_off) }.cast::<SiftCacheLruNode>()
}
#[inline]
unsafe fn entry_of(c: &SiftCacheLru, n: *mut DListNode) -> *mut c_void {
    unsafe { n.cast::<u8>().sub(c.node_off) }.cast::<c_void>()
}
fn lru_victim(c: &mut SiftCacheLru) -> *mut c_void {
    unsafe {
        if c.htab.is_null() || dlist_is_empty(&c.lru) {
            return ptr::null_mut();
        }
        let head_node = dlist_head_node(&mut c.lru);
        let entry = entry_of(c, head_node);
        let used = (*node_of(c, entry)).used;
        if c.hold_in_xact && crate::crt::cachebudget_evict::sift_cache_used_in_xact(used) {
            ptr::null_mut()
        } else {
            entry
        }
    }
}
pub unsafe extern "C" fn sift_cache_lru_find(
    c: *mut SiftCacheLru,
    key: *const c_void,
) -> *mut c_void {
    unsafe {
        let Some(c) = c.as_mut() else {
            return ptr::null_mut();
        };
        if c.htab.is_null() {
            ptr::null_mut()
        } else {
            hash_search(c.htab, key, HASH_FIND, ptr::null_mut())
        }
    }
}
pub unsafe extern "C" fn sift_cache_lru_touch(c: *mut SiftCacheLru, entry: *mut c_void) {
    unsafe {
        let Some(c) = c.as_mut() else {
            return;
        };
        if entry.is_null() {
            return;
        }
        let n = node_of(c, entry);
        (*n).used = crate::crt::cachebudget_evict::sift_cache_tick();
        dlist_move_tail(&mut c.lru, ptr::addr_of_mut!((*n).lru));
    }
}
pub unsafe extern "C" fn sift_cache_lru_context(c: *mut SiftCacheLru) -> *mut HostMemCtx {
    unsafe {
        let Some(c) = c.as_mut() else {
            return ptr::null_mut();
        };
        if c.cx.is_null() {
            c.cx = cache_create_context(c.name);
            dlist_init(&mut c.lru);
            crate::crt::cachebudget_evict::sift_cache_register(c.kind.cast());
        }
        c.cx
    }
}
pub unsafe extern "C" fn sift_cache_lru_enter(
    c: *mut SiftCacheLru,
    key: *const c_void,
) -> *mut c_void {
    unsafe {
        let Some(c) = c.as_mut() else {
            return ptr::null_mut();
        };
        if c.htab.is_null() {
            let hcxt = sift_cache_lru_context(c);
            let hname = if c.htab_name.is_null() {
                c.name
            } else {
                c.htab_name
            };
            c.htab = hash_create(hname, 16, c.keysize, c.entrysize, hcxt);
            if c.htab.is_null() {
                return ptr::null_mut();
            }
        }
        let mut found = false;
        let entry = hash_search(c.htab, key, HASH_ENTER, &mut found);
        if entry.is_null() {
            return ptr::null_mut();
        }
        if found {
            if let Some(drop_fn) = c.drop_fn {
                drop_fn(entry);
            }
            dlist_delete(ptr::addr_of_mut!((*node_of(c, entry)).lru));
        }
        if c.entrysize > c.keysize {
            ptr::write_bytes(
                entry.cast::<u8>().add(c.keysize),
                0,
                c.entrysize - c.keysize,
            );
        }
        let n = node_of(c, entry);
        dlist_push_tail(&mut c.lru, ptr::addr_of_mut!((*n).lru));
        (*n).used = crate::crt::cachebudget_evict::sift_cache_tick();
        entry
    }
}
pub unsafe extern "C" fn sift_cache_lru_remove(c: *mut SiftCacheLru, entry: *mut c_void) {
    unsafe {
        let Some(c) = c.as_mut() else {
            return;
        };
        if entry.is_null() {
            return;
        }
        if let Some(drop_fn) = c.drop_fn {
            drop_fn(entry);
        }
        dlist_delete(ptr::addr_of_mut!((*node_of(c, entry)).lru));
        hash_search(c.htab, entry, HASH_REMOVE, ptr::null_mut());
        if dlist_is_empty(&c.lru) {
            cache_destroy_hash(c.htab);
            c.htab = ptr::null_mut();
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_oldest(ctx: *mut c_void) -> u64 {
    unsafe {
        let Some(c) = ctx.cast::<SiftCacheLru>().as_mut() else {
            return u64::MAX;
        };
        let entry = lru_victim(c);
        if entry.is_null() {
            u64::MAX
        } else {
            (*node_of(c, entry)).used
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_evict(ctx: *mut c_void) -> bool {
    unsafe {
        let Some(c) = ctx.cast::<SiftCacheLru>().as_mut() else {
            return false;
        };
        let entry = lru_victim(c);
        if entry.is_null() {
            return false;
        }
        sift_cache_lru_remove(c, entry);
        true
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_clear(ctx: *mut c_void) {
    while unsafe { sift_cache_lru_evict(ctx) } {}
}
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_root_cache_lru: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_cache_lru_context as *const ::core::ffi::c_void,
    sift_cache_lru_enter as *const ::core::ffi::c_void,
    sift_cache_lru_find as *const ::core::ffi::c_void,
    sift_cache_lru_remove as *const ::core::ffi::c_void,
    sift_cache_lru_touch as *const ::core::ffi::c_void,
]);
