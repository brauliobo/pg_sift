use sift_pg_f2_storage::host::ShmHost;
pub(super) const SHM_HOST: ShmHost = ShmHost {
    sift_maint_req_merge: crate::sys::shm::maint_jobs::sift_maint_req_merge,
    sift_comb_pool_init: crate::sys::shm::shm_combiner::sift_comb_pool_init,
    sift_shm_dhash_delete: crate::sys::shm::shm_dhash::sift_shm_dhash_delete,
    sift_shm_dhash_delete_if: crate::sys::shm::shm_dhash::sift_shm_dhash_delete_if,
    sift_shm_dhash_pin_or_insert: crate::sys::shm::shm_dhash::sift_shm_dhash_pin_or_insert,
    sift_shm_dhash_unpin: crate::sys::shm::shm_dhash::sift_shm_dhash_unpin,
    sift_lease_gen_cursor: crate::sys::shm::shm_lease::sift_lease_gen_cursor,
    sift_lease_page_drain: crate::sys::shm::shm_lease::sift_lease_page_drain,
    sift_lease_page_fill: crate::sys::shm::shm_lease::sift_lease_page_fill,
    sift_lease_page_recovered: crate::sys::shm::shm_lease::sift_lease_page_recovered,
    sift_lease_page_room: crate::sys::shm::shm_lease::sift_lease_page_room,
    sift_lease_page_take: crate::sys::shm::shm_lease::sift_lease_page_take,
    sift_lease_retired_drain: crate::sys::shm::shm_lease::sift_lease_retired_drain,
    #[cfg(feature = "testing")]
    sift_lease_test_evict: crate::sys::shm::shm_lease::sift_lease_test_evict,
    sift_lease_vblock_cursor: crate::sys::shm::shm_lease::sift_lease_vblock_cursor,
    sift_shm_manifest_invalidate: crate::sys::shm::shm_manifest_epoch::sift_shm_manifest_invalidate,
    sift_shm_manifest_register_invalidator:
        crate::sys::shm::shm_manifest_epoch::sift_shm_manifest_register_invalidator,
};
