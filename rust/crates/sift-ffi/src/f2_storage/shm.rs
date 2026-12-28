use sift_pg_f2_storage::host::ShmHost;
pub(super) const SHM_HOST: ShmHost = ShmHost {
    sift_maint_req_merge: crate::sys::shm::maint::jobs::sift_maint_req_merge,
    sift_comb_pool_init: crate::sys::shm::combiner::sift_comb_pool_init,
    sift_shm_dhash_delete: |a0, a1, a2| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_delete(a0, a1.cast(), a2)
    },
    sift_shm_dhash_delete_if: crate::sys::shm::dhash::sift_shm_dhash_delete_if,
    sift_shm_dhash_pin_or_insert: |a0, a1, a2, a3, a4, a5, a6| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_pin_or_insert(a0, a1.cast(), a2, a3, a4, a5, a6)
    },
    sift_shm_dhash_unpin: crate::sys::shm::dhash::sift_shm_dhash_unpin,
    sift_lease_gen_cursor: crate::sys::shm::lease::sift_lease_gen_cursor,
    sift_lease_page_drain: crate::sys::shm::lease::sift_lease_page_drain,
    sift_lease_page_fill: crate::sys::shm::lease::sift_lease_page_fill,
    sift_lease_page_recovered: crate::sys::shm::lease::sift_lease_page_recovered,
    sift_lease_page_room: crate::sys::shm::lease::sift_lease_page_room,
    sift_lease_page_take: crate::sys::shm::lease::sift_lease_page_take,
    sift_lease_retired_drain: crate::sys::shm::lease::sift_lease_retired_drain,
    #[cfg(feature = "testing")]
    sift_lease_test_evict: crate::sys::shm::lease::sift_lease_test_evict,
    sift_lease_vblock_cursor: crate::sys::shm::lease::sift_lease_vblock_cursor,
    sift_shm_manifest_invalidate: crate::sys::shm::manifest_epoch::sift_shm_manifest_invalidate,
    sift_shm_manifest_register_invalidator:
        crate::sys::shm::manifest_epoch::sift_shm_manifest_register_invalidator,
};
