use sift_pg_table::host::SysBHost;
pub(super) static TABLE: SysBHost = SysBHost {
    #[cfg(feature = "host-pg")]
    sift_rs_shm_tid_lease_floor: crate::sys::shm::tid::sift_rs_shm_tid_lease_floor,
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_attach: crate::sys::crt::host::shm::sift_shm_dhash_attach,
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_ctrl_init: crate::sys::crt::host::shm::sift_shm_dhash_ctrl_init,
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_delete: |a0, a1, a2| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_delete(a0, a1.cast(), a2)
    },
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_delete_if: crate::sys::shm::dhash::sift_shm_dhash_delete_if,
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_insert_capped: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_insert_capped(a0, a1.cast(), a2, a3, a4, a5)
    },
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_lookup_copy: |a0, a1, a2, a3| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_lookup_copy(a0, a1.cast(), a2, a3)
    },
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_mutate: |a0, a1, a2, a3, a4, a5, a6| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_mutate(a0, a1.cast(), a2, a3, a4, a5, a6)
    },
    #[cfg(feature = "host-pg")]
    sift_shm_dhash_visit: |a0, a1, a2, a3, a4| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_visit(a0, a1.cast(), a2, a3, a4)
    },
    #[cfg(feature = "host-pg")]
    sift_shm_host_lwlock_try: |a0| unsafe {
        crate::sys::crt::host::shm::sift_shm_host_lwlock_try(a0.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_shm_host_mcxt_delete: crate::sys::crt::host::shm::sift_shm_host_mcxt_delete,
    #[cfg(feature = "host-pg")]
    sift_shm_manifest_invalidate: crate::sys::shm::manifest_epoch::sift_shm_manifest_invalidate,
    #[cfg(feature = "host-pg")]
    sift_shm_manifest_register_drop:
        crate::sys::shm::manifest_epoch::sift_shm_manifest_register_drop,
    #[cfg(feature = "host-pg")]
    sift_shm_manifest_register_invalidator:
        crate::sys::shm::manifest_epoch::sift_shm_manifest_register_invalidator,
    #[cfg(feature = "host-pg")]
    sift_shm_register_before_exit: crate::sys::crt::host::shm_budget::sift_shm_register_before_exit,
    #[cfg(feature = "host-pg")]
    sift_shm_tid_lease_acquire: crate::sys::shm::tid::sift_shm_tid_lease_acquire,
    #[cfg(feature = "host-pg")]
    sift_shm_tid_lease_release: crate::sys::shm::tid::sift_shm_tid_lease_release,
    #[cfg(feature = "host-pg")]
    sift_shm_tid_vm_changes: crate::sys::shm::tid::sift_shm_tid_vm_changes,
    #[cfg(feature = "host-pg")]
    sift_standby_safe_horizon: crate::sys::maint::pace_crash::sift_standby_safe_horizon,
    #[cfg(feature = "host-pg")]
    sift_struct_epoch_hold: crate::sys::crt::host::shm::sift_struct_epoch_hold,
    #[cfg(feature = "host-pg")]
    sift_subxact_callback: crate::sys::crt::dispatch::sift_subxact_callback,
    #[cfg(feature = "host-pg")]
    sift_tbl_pop_new_format: crate::sys::crt::meta_peek::sift_tbl_pop_new_format,
    #[cfg(feature = "host-pg")]
    sift_tbl_push_new_format: crate::sys::crt::meta_peek::sift_tbl_push_new_format,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_active: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_active,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_fractions: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_fractions,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_evict_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_evict_cb,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_exit_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_exit_cb,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_inval_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_inval_cb,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_open: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_open,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_release: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_release,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_set: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_set,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_wake: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_wake,
    #[cfg(feature = "host-pg")]
    sift_tbl_vm_lease_xact_cb: crate::sys::shm::tbl_vm_lease::sift_tbl_vm_lease_xact_cb,
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "testing")]
    sift_tid_dyn_test_disable: crate::sys::shm::tid::sift_tid_dyn_test_disable,
    #[cfg(feature = "host-pg")]
    sift_vacuum_rewrite_budget: crate::sys::maint::vacuum::sift_vacuum_rewrite_budget,
    #[cfg(feature = "host-pg")]
    sift_vacuum_rewrite_cap: crate::sys::maint::vacuum::sift_vacuum_rewrite_cap,
    #[cfg(feature = "host-pg")]
    sift_vacuum_say_deferred: crate::sys::maint::vacuum::sift_vacuum_say_deferred,
    #[cfg(feature = "host-pg")]
    sift_worker_paced: crate::sys::crt::worker::sift_worker_paced,
    #[cfg(feature = "host-pg")]
    sift_xact_callback: crate::sys::crt::dispatch::sift_xact_callback,
    #[cfg(feature = "host-pg")]
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    #[cfg(feature = "host-pg")]
    sift_xact_track_file: crate::sys::crt::ops_inspect::sift_xact_track_file,
    #[cfg(feature = "host-pg")]
    sift_xid_cache_init: crate::sys::crt::xid_cache::sift_xid_cache_init,
    #[cfg(feature = "host-pg")]
    sift_xid_cache_status: crate::sys::crt::xid_cache::sift_xid_cache_status,
    #[cfg(feature = "host-pg")]
    sift_xid_horizon_init: crate::sys::crt::xid_cache::sift_xid_horizon_init,
    #[cfg(feature = "host-pg")]
    sift_xid_horizon_status: crate::sys::crt::xid_cache::sift_xid_horizon_status,
};
