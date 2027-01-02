use sift_pg_f2_storage::host::StorageRuntimeHost;
pub(super) const RUNTIME_HOST: StorageRuntimeHost = StorageRuntimeHost {
    sift_shm_manifest_invalidate: crate::sys::shm::manifest_epoch::sift_shm_manifest_invalidate,
    sift_cc_close: crate::sys::runtime::codec::sift_cc_close,
    sift_cc_rs_handle: crate::sys::runtime::codec::sift_cc_rs_handle,
    sift_dsm_join: crate::sys::csys::dsmreg_entry::sift_dsm_join,
    core_tranche_new: crate::sys::crt::vis_dsm::core_tranche_new,
    core_tranche_register: crate::sys::crt::vis_dsm::core_tranche_register,
    sift_cache_lru_context: crate::sys::root::cache::lru::sift_cache_lru_context,
    sift_cache_free: crate::sys::crt::host::cache_prog::sift_cache_free,
    sift_maint_rel_claimed: crate::sys::maint::table::sift_maint_rel_claimed,
    sift_inspect_lock_busy: crate::sys::crt::host::sql::sift_inspect_lock_busy,
    sift_fsm_struct_reuse_redo: crate::sys::crt::host::sql_inspect::sift_fsm_struct_reuse_redo,
    sift_col_delta_append_redo: crate::table::cd::xlog::sift_col_delta_append_redo,
    sift_col_delta_append_desc: crate::table::cd::xlog::sift_col_delta_append_desc,
};
