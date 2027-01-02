//! PostgreSQL WAL, deletion-vector, pending-delete, and unique-filter C-ABI leaves
//! ported from `postgres/buf/wal/`.
pub mod href;
pub mod redo;
pub mod xlog;

#[inline]
pub(super) unsafe fn init_lru_kind(
    lru: &core::cell::UnsafeCell<crate::host::SiftCacheLru>,
    kind: &core::cell::UnsafeCell<sift_pg_col::host::types::CCacheKind>,
) -> *mut crate::host::SiftCacheLru {
    unsafe {
        let lru_p = lru.get();
        if (*lru_p).kind.is_null() {
            let (kind_p, root) = (kind.get(), &crate::host::bindings().root);
            ((*kind_p).oldest, (*kind_p).evict_one, (*kind_p).evict_all, (*kind_p).ctx) = (
                Some(root.sift_cache_lru_oldest),
                Some(root.sift_cache_lru_evict),
                Some(root.sift_cache_lru_clear),
                lru_p.cast(),
            );
            (*lru_p).kind = kind_p.cast();
        }
        lru_p
    }
}
