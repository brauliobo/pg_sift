use sift_pg_table::host::SysBHost;
pub(super) static TABLE: SysBHost = SysBHost {
    sift_rs_shm_tid_lease_floor: crate::sys::shm::tid::sift_rs_shm_tid_lease_floor,
    sift_shm_dhash_attach: crate::sys::crt::host::shm::sift_shm_dhash_attach,
    sift_shm_dhash_ctrl_init: crate::sys::crt::host::shm::sift_shm_dhash_ctrl_init,
    sift_shm_dhash_delete: |a0, a1, a2| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_delete(a0, a1.cast(), a2)
    },
    sift_shm_dhash_delete_if: crate::sys::shm::dhash::sift_shm_dhash_delete_if,
    sift_shm_dhash_insert_capped: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_insert_capped(a0, a1.cast(), a2, a3, a4, a5)
    },
    sift_shm_dhash_lookup_copy: |a0, a1, a2, a3| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_lookup_copy(a0, a1.cast(), a2, a3)
    },
    sift_shm_dhash_mutate: |a0, a1, a2, a3, a4, a5, a6| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_mutate(a0, a1.cast(), a2, a3, a4, a5, a6)
    },
    sift_shm_dhash_visit: |a0, a1, a2, a3, a4| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_visit(a0, a1.cast(), a2, a3, a4)
    },
    sift_shm_host_lwlock_try: |a0| unsafe {
        crate::sys::crt::host::shm::sift_shm_host_lwlock_try(a0.cast())
    },
    sift_shm_host_mcxt_delete: crate::sys::crt::host::shm::sift_shm_host_mcxt_delete,
    sift_shm_manifest_invalidate: crate::sys::shm::manifest_epoch::sift_shm_manifest_invalidate,
    sift_shm_manifest_register_drop:
        crate::sys::shm::manifest_epoch::sift_shm_manifest_register_drop,
    sift_shm_manifest_register_invalidator:
        crate::sys::shm::manifest_epoch::sift_shm_manifest_register_invalidator,
    sift_shm_register_before_exit: crate::sys::crt::host::shm_budget::sift_shm_register_before_exit,
    sift_shm_tid_lease_acquire: crate::sys::shm::tid::sift_shm_tid_lease_acquire,
    sift_shm_tid_lease_release: crate::sys::shm::tid::sift_shm_tid_lease_release,
    sift_shm_tid_vm_changes: crate::sys::shm::tid::sift_shm_tid_vm_changes,
    sift_standby_safe_horizon: crate::sys::maint::pace_crash::sift_standby_safe_horizon,
    sift_struct_epoch_hold: crate::sys::crt::host::shm::sift_struct_epoch_hold,
    sift_subxact_callback: crate::sys::crt::dispatch::sift_subxact_callback,
    sift_tbl_pop_new_format: crate::sys::crt::meta_peek::sift_tbl_pop_new_format,
    sift_tbl_push_new_format: crate::sys::crt::meta_peek::sift_tbl_push_new_format,
    sift_tbl_vm_active: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_active,
    sift_tbl_vm_fractions: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_fractions,
    sift_tbl_vm_lease_evict_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_evict_cb,
    sift_tbl_vm_lease_exit_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_exit_cb,
    sift_tbl_vm_lease_inval_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_inval_cb,
    sift_tbl_vm_lease_open: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_open,
    sift_tbl_vm_lease_release: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_release,
    sift_tbl_vm_lease_set: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_set,
    sift_tbl_vm_lease_wake: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_wake,
    sift_tbl_vm_lease_xact_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_xact_cb,
    #[cfg(feature = "testing")]
    sift_tid_dyn_test_disable: crate::sys::shm::tid::sift_tid_dyn_test_disable,
    sift_vacuum_rewrite_budget: crate::sys::maint::vacuum::sift_vacuum_rewrite_budget,
    sift_vacuum_rewrite_cap: crate::sys::maint::vacuum::sift_vacuum_rewrite_cap,
    sift_vacuum_say_deferred: crate::sys::maint::vacuum::sift_vacuum_say_deferred,
    sift_worker_paced: crate::sys::crt::worker::sift_worker_paced,
    sift_xact_callback: crate::sys::crt::dispatch::sift_xact_callback,
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    sift_xact_track_file: crate::sys::crt::ops_inspect::sift_xact_track_file,
    sift_xid_cache_init: crate::sys::crt::xid_cache::sift_xid_cache_init,
    sift_xid_cache_status: crate::sys::crt::xid_cache::sift_xid_cache_status,
    sift_xid_horizon_init: crate::sys::crt::xid_cache::sift_xid_horizon_init,
    sift_xid_horizon_status: crate::sys::crt::xid_cache::sift_xid_horizon_status,
};
