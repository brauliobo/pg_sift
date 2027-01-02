//! The filters of unique indexes that this backend keeps. The cache can drop one that no transaction uses.

use crate::f2::storage::l0::uniq::CRelFileLocator;
use core::ffi::{CStr, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::abi::shared_types::{SiftCacheLru, SiftCacheLruNode};
use sift_pg_base::pg::{McxtOps as _, McxtRef};

#[repr(C)]
struct UniqueFilterKey {
    part_id: u64,
    locator: CRelFileLocator,
}

/// As `FilterEntry` in C.
#[repr(C)]
struct FilterEntry {
    key: UniqueFilterKey,
    filter: *mut c_void,
    node: SiftCacheLruNode,
    in_use: bool,
}

/// C deletes the memory of a filter through the first field.
#[repr(C)]
struct Stored<T> {
    memory: FilterMemory,
    filter: T,
}

#[repr(transparent)]
struct FilterMemory(*mut HostMemCtx);

impl Drop for FilterMemory {
    fn drop(&mut self) {
        unsafe { (crate::host::bindings().crt.sift_cache_delete_context)(self.0) };
    }
}

unsafe extern "C" {
    safe fn sift_uniq_filters(parts: bool) -> *mut SiftCacheLru;
    safe fn sift_uniq_filters_drop(parts: bool, locator: &CRelFileLocator);
}

/// A kind of filter. `In<'c>` is one that lives in memory of `'c`.
pub(super) trait FilterKind {
    type In<'c>;
    fn of_parts() -> bool;
    fn name() -> &'static CStr;
    fn new<'c>(memory: McxtRef<'c>) -> Result<Self::In<'c>, SiftError>;
}

/// A filter that nobody else uses. The cache keeps it until the transaction ends.
pub(super) struct CachedFilter<K>(NonNull<FilterEntry>, PhantomData<K>);

/// Whether the cache has room for `bytes`, after it dropped what no transaction uses.
pub(super) fn has_room(bytes: usize) -> bool {
    // SAFETY: a filter that is in use belongs to the running transaction, and those are kept.
    unsafe { (crate::host::bindings().crt.sift_cache_room)(bytes) }
}

/// Whether the cache still fits its budget.
pub(super) fn fits() -> bool {
    // SAFETY: as above.
    unsafe { (crate::host::bindings().crt.sift_cache_commit)() }
}

/// Drops the filters of a file.
pub(crate) fn sift_uniq_filters_forget(locator: &CRelFileLocator) {
    for parts in [false, true] {
        sift_uniq_filters_drop(parts, locator);
    }
}

fn make<'a, K: FilterKind>() -> Result<&'a mut Stored<K::In<'a>>, SiftError> {
    // SAFETY: the name is static, the context is new, and the filter in it is reached only through its entry.
    unsafe {
        let memory = sift_pg_base::guard::host_out(ptr::null_mut(), |out, err| {
            (crate::host::bindings().crt.sift_rs_r3_cache_create_context)(K::name().as_ptr(), out, err)
        })?;
        let memory = FilterMemory(memory);
        let inside = McxtRef::from_raw(memory.0);
        let filter = K::new(inside)?;
        Ok(inside.boxed(Stored { memory, filter })?.leak())
    }
}

impl<K: FilterKind> CachedFilter<K> {
    pub(super) fn find(locator: CRelFileLocator, part_id: u64) -> Result<Option<Self>, SiftError> {
        let key = UniqueFilterKey { part_id, locator };
        // SAFETY: the list has entries of this type and finds one by its key.
        unsafe {
            let found = (crate::host::bindings().root.sift_cache_lru_find)(
                sift_uniq_filters(K::of_parts()),
                (&raw const key).cast(),
            )
            .cast::<FilterEntry>();
            let Some(entry) = NonNull::new(found) else { return Ok(None) };
            (crate::host::bindings().root.sift_cache_lru_touch)(sift_uniq_filters(K::of_parts()), found.cast());
            Self::take(entry).map(Some)
        }
    }

    /// Finds the filter or makes one. `None` when the cache has no room for it.
    pub(super) fn find_or_make(locator: CRelFileLocator, part_id: u64) -> Result<Option<Self>, SiftError> {
        if let Some(found) = Self::find(locator, part_id)? {
            return Ok(Some(found));
        }
        if !has_room(8192) {
            return Ok(None);
        }
        let (filter, key) = (make::<K>()?, UniqueFilterKey { part_id, locator });
        let (list, by) = (sift_uniq_filters(K::of_parts()), (&raw const key).cast());
        // SAFETY: as in `find`. A new entry gets its filter before anyone sees it.
        unsafe {
            let entered = (crate::host::bindings().root.sift_cache_lru_enter)(list, by).map(|raw| {
                let entry = raw.cast::<FilterEntry>();
                if let Some(entry) = entry.as_mut() {
                    (entry.filter, entry.in_use) = (ptr::from_mut(filter).cast(), false);
                }
                entry
            });
            match entered.map(NonNull::new) {
                Ok(Some(entry)) => Self::take(entry).map(Some),
                failed => {
                    drop(ptr::read(&filter.memory));
                    failed?;
                    Err(SiftError::invariant("the cache made no entry"))
                }
            }
        }
    }

    /// # Safety
    /// The entry is one of this kind and has a filter.
    unsafe fn take(mut entry: NonNull<FilterEntry>) -> Result<Self, SiftError> {
        // SAFETY: the caller vouches for the entry.
        if core::mem::replace(unsafe { &mut entry.as_mut().in_use }, true) {
            return Err(SiftError::invariant("a filter of a unique index is used while it changes"));
        }
        Ok(Self(entry, PhantomData))
    }

    /// When a transaction last asked for the filter.
    pub(super) fn used(&self) -> u64 {
        // SAFETY: the entry lives while it is in use.
        unsafe { self.0.as_ref() }.node.used
    }

    /// Starts again with an empty filter.
    pub(super) fn renew(&mut self) -> Result<(), SiftError> {
        let fresh = ptr::from_mut(make::<K>()?).cast();
        let old = core::mem::replace(&mut self.entry_mut().filter, fresh);
        // SAFETY: nothing borrows the old filter.
        unsafe { drop(old.cast::<FilterMemory>().read()) };
        Ok(())
    }

    pub(super) fn with<R>(&mut self, change: impl for<'c> FnOnce(McxtRef<'c>, &mut K::In<'c>) -> R) -> R {
        // SAFETY: the filter was made for this kind and lives in its memory. The mark in the entry makes this
        // the only borrow.
        unsafe {
            let stored = &mut *self.0.as_ref().filter.cast::<Stored<K::In<'_>>>();
            change(McxtRef::from_raw(stored.memory.0), &mut stored.filter)
        }
    }
}

impl<K> CachedFilter<K> {
    fn entry_mut(&mut self) -> &mut FilterEntry {
        // SAFETY: the entry lives and is exclusively borrowed while in use.
        unsafe { self.0.as_mut() }
    }
}

impl<K> Drop for CachedFilter<K> {
    fn drop(&mut self) {
        self.entry_mut().in_use = false;
    }
}
