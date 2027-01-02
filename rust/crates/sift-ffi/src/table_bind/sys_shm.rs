use sift_pg_table::host::SysBHost;
pub(super) static TABLE: SysBHost = SysBHost {
    sift_rs_shm_tid_lease_floor: crate::sys::shm::tid::sift_rs_shm_tid_lease_floor,
    sift_shm_dhash_attach: crate::sys::shm::dhash::sift_shm_dhash_attach,
    sift_shm_dhash_ctrl_init: crate::sys::shm::dhash::sift_shm_dhash_ctrl_init,
    sift_shm_dhash_delete: crate::sys::shm::dhash::sift_shm_dhash_delete,
    sift_shm_dhash_delete_if: crate::sys::shm::dhash::sift_shm_dhash_delete_if,
    sift_shm_dhash_insert_capped: crate::sys::shm::dhash::sift_shm_dhash_insert_capped,
    sift_shm_dhash_lookup_copy: crate::sys::shm::dhash::sift_shm_dhash_lookup_copy,
    sift_shm_dhash_mutate: crate::sys::shm::dhash::sift_shm_dhash_mutate,
    sift_shm_dhash_visit: crate::sys::shm::dhash::sift_shm_dhash_visit,
    sift_shm_host_lwlock_try: |a0| unsafe { crate::sys::crt::host::shm::sift_shm_host_lwlock_try(a0.cast()) },
    sift_shm_host_mcxt_delete: crate::sys::crt::host::shm::sift_shm_host_mcxt_delete,
    manifest_invalidate: crate::sys::shm::manifest_epoch::manifest_invalidate,
    sift_shm_manifest_register_drop: crate::sys::shm::manifest_epoch::sift_shm_manifest_register_drop,
    sift_shm_manifest_register_invalidator: crate::sys::shm::manifest_epoch::sift_shm_manifest_register_invalidator,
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
    sift_worker_nap: crate::sys::crt::worker::sift_worker_nap,
    sift_worker_paced: crate::sys::crt::worker::sift_worker_paced,
    sift_scans_note: |rel, meta| unsafe {
        crate::sys::crt::reads::sift_scans_note(
            rel.as_ref(),
            meta.cast::<sift_abi::handles::SiftMetaPageData>().as_ref(),
        );
    },
    sift_reads_flush_scans: |rel, scans| unsafe {
        crate::sys::crt::host::runtime::sift_reads_flush(
            rel.as_ref(),
            None,
            None,
            scans.cast::<core::mem::MaybeUninit<crate::sys::crt::reads::CMetaReads>>().as_mut(),
        );
    },
    sift_tomb_entries: |rel, dir| unsafe {
        if let Some(r) = rel.as_ref() {
            sift_pg_f1::tomb::page_access::sift_tomb_entries(
                r,
                dir.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>().as_ref(),
            )
        } else {
            0
        }
    },
    sift_dir_copy: |snap| unsafe { sift_pg_f1::store::directory_exports::sift_dir_copy(snap.cast()).cast() },
    sift_dir_update: |rel, chg| unsafe { sift_pg_f1::store::abi::sift_dir_update(rel, chg.cast()) },
    sift_maint_unlock: |rel| unsafe { crate::sys::maint::core::sift_maint_unlock(rel.as_ref()) },
    sift_check_inspect: crate::sys::crt::host::sql_inspect::sift_check_inspect,
    sift_cbatch_add_ver: |b, row, xmin, cmin, err| unsafe {
        sift_pg_f1::core::batch_copy::sift_rs_cbatch_add_ver(b.cast(), row.cast(), xmin, cmin, err)
    },
    sift_cbatch_create: |mcxt, schema| unsafe {
        sift_pg_f1::core::batch::sift_cbatch_create(mcxt, schema.cast()).cast()
    },
    sift_page_init: crate::sys::crt::host::sql_inspect::sift_page_init,
    sift_xact_callback: crate::sys::crt::dispatch::sift_xact_callback,
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    sift_xact_track_file: crate::sys::crt::ops_inspect::sift_xact_track_file,
    sift_xid_cache_init: crate::sys::crt::xid_cache::sift_xid_cache_init,
    sift_xid_cache_status: crate::sys::crt::xid_cache::sift_xid_cache_status,
    sift_xid_horizon_init: crate::sys::crt::xid_cache::sift_xid_horizon_init,
    sift_xid_horizon_status: crate::sys::crt::xid_cache::sift_xid_horizon_status,
};
