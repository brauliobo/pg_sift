use crate::crt::entry::{cache_create_context, cache_destroy_hash};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
pub use sift_pg_agg_abi::sys::root_cache_lru::{SiftCacheLru, SiftCacheLruNode};
use sift_pg_base::pg::dlist;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{
    HASH_BLOBS, HASH_CONTEXT, HASH_ELEM, HASHACTION, HASHCTL, HTAB, dlist_node, hash_create, hash_search,
};
#[inline]
unsafe fn node_of(c: &SiftCacheLru, entry: *mut c_void) -> *mut SiftCacheLruNode {
    unsafe { entry.cast::<u8>().add(c.node_off) }.cast::<SiftCacheLruNode>()
}
#[inline]
unsafe fn entry_of(c: &SiftCacheLru, n: *mut dlist_node) -> *mut u8 {
    unsafe { n.cast::<u8>().sub(c.node_off) }
}
fn lru_victim(c: &mut SiftCacheLru) -> *mut u8 {
    unsafe {
        let oldest = dlist::first(&c.lru);
        if c.htab.is_null() || oldest.is_null() {
            return ptr::null_mut();
        }
        let entry = entry_of(c, oldest);
        let used = (&*node_of(c, entry.cast())).used;
        if c.hold_in_xact && crate::crt::cachebudget_evict::sift_cache_used_in_xact(used) {
            ptr::null_mut()
        } else {
            entry
        }
    }
}
pub unsafe extern "C" fn sift_cache_lru_find(c: *mut SiftCacheLru, key: *const c_void) -> *mut c_void {
    let Some(c) = (unsafe { c.as_mut() }) else {
        return ptr::null_mut();
    };
    if c.htab.is_null() {
        ptr::null_mut()
    } else {
        unsafe { hash_search(c.htab.cast(), key, HASHACTION::HASH_FIND, ptr::null_mut()) }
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
        let n = &mut *node_of(c, entry);
        n.used = crate::crt::cachebudget_evict::sift_cache_tick();
        dlist::unlink(&raw mut n.lru);
        dlist::push_last(&mut c.lru, &raw mut n.lru);
    }
}
/// The memory context of the cache, made on first use.
///
/// # Safety
/// `c` describes a cache of this backend.
fn lru_context(c: &mut SiftCacheLru) -> Result<*mut HostMemCtx, SiftError> {
    if c.cx.is_null() {
        // SAFETY: the caller upholds the contract.
        unsafe {
            c.cx = cache_create_context(c.name)?;
            crate::crt::cachebudget_evict::sift_cache_register(c.kind.cast());
        }
    }
    Ok(c.cx)
}
/// The hash table of the cache, made on first use.
///
/// # Safety
/// As [`context`].
fn table(c: &mut SiftCacheLru) -> Result<*mut HTAB, SiftError> {
    if c.htab.is_null() {
        // SAFETY: the caller upholds the contract; the closure holds nothing to drop.
        unsafe {
            let info = HASHCTL {
                keysize: c.keysize,
                entrysize: c.entrysize,
                hcxt: lru_context(c)?.cast(),
                ..HASHCTL::new_zeroed()
            };
            let name = if c.htab_name.is_null() { c.name } else { c.htab_name };
            let flags = HASH_ELEM | HASH_BLOBS | HASH_CONTEXT;
            c.htab = pg_try_call(|| hash_create(name, 16, &info, flags))?.cast();
        }
    }
    Ok(c.htab.cast())
}
/// Adds an entry for `key`, or empties the one it has, and returns it.
///
/// # Safety
/// `c` describes a cache of this backend and `key` has its key size.
pub unsafe fn enter(c: *mut SiftCacheLru, key: *const c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: the caller upholds the contract; an entry has a key, a node and `entrysize` bytes.
    unsafe {
        let c = &mut *c;
        let htab = table(c)?;
        let mut found = false;
        let entry = pg_try_call(|| hash_search(htab, key, HASHACTION::HASH_ENTER, &raw mut found))?;
        if found {
            if let Some(drop_fn) = c.drop_fn {
                drop_fn(entry);
            }
            dlist::unlink(&raw mut (*node_of(c, entry)).lru);
        }
        let entry_bytes = sift_pg_base::guard::opt_slice_mut(entry.cast::<u8>(), c.entrysize);
        entry_bytes[c.keysize..].fill(0);
        let n = node_of(c, entry);
        dlist::push_last(&raw mut c.lru, &raw mut (*n).lru);
        (*n).used = crate::crt::cachebudget_evict::sift_cache_tick();
        Ok(entry)
    }
}
/// [`context`] for C, which gets the error raised.
///
/// # Safety
/// As [`context`].
pub extern "C" fn sift_cache_lru_context(c: Option<&mut SiftCacheLru>) -> *mut HostMemCtx {
    let Some(c) = c else { return ptr::null_mut() };
    pg_global::result_out(ptr::null_mut(), |out| lru_context(c).map(|cx| *out = cx))
}
/// [`enter`] for C, which gets the error raised.
///
/// # Safety
/// As [`enter`].
pub unsafe extern "C" fn sift_cache_lru_enter(c: *mut SiftCacheLru, key: *const c_void) -> *mut c_void {
    // SAFETY: the caller upholds the contract; no value to drop is alive.
    unsafe { pg_global::result_out(ptr::null_mut(), |out| enter(c, key).map(|entry| *out = entry)) }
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
        dlist::unlink(&raw mut (&mut *node_of(c, entry)).lru);
        hash_search(c.htab.cast(), entry, HASHACTION::HASH_REMOVE, ptr::null_mut());
        if dlist::first(&c.lru).is_null() {
            let htab = core::mem::replace(&mut c.htab, ptr::null_mut());
            sift_pg_base::pg::frame::global::result(|| cache_destroy_hash(htab.cast()));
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
        if entry.is_null() { u64::MAX } else { (&*node_of(c, entry.cast())).used }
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
        sift_cache_lru_remove(c, entry.cast());
        true
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_lru_clear(ctx: *mut c_void) {
    while unsafe { sift_cache_lru_evict(ctx) } {}
}
