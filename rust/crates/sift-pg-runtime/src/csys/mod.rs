pub mod dsmreg_entry;
pub mod par_morsel;
pub mod par_pool;
pub mod shm_dsmreg;
pub mod sql_api;
pub mod sql_status;
pub mod store;
pub mod store_qual;
pub mod vis;
pub mod vis_entry;
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_csys: sift_pg_base::FnTable<23> = sift_pg_base::FnTable([
    dsmreg_entry::sift_dsm_attach as *const ::core::ffi::c_void,
    dsmreg_entry::sift_dsm_entry as *const ::core::ffi::c_void,
    dsmreg_entry::sift_dsm_find as *const ::core::ffi::c_void,
    dsmreg_entry::sift_dsm_join as *const ::core::ffi::c_void,
    dsmreg_entry::sift_dsm_try_warm as *const ::core::ffi::c_void,
    sql_api::sift_api_am_by_oid as *const ::core::ffi::c_void,
    sql_api::sift_api_am_name as *const ::core::ffi::c_void,
    sql_api::sift_api_am_of as *const ::core::ffi::c_void,
    sql_api::sift_api_shrink_blocked_by as *const ::core::ffi::c_void,
    store::sift_store_ops_any as *const ::core::ffi::c_void,
    store::sift_store_ops_any_am as *const ::core::ffi::c_void,
    store::sift_store_ops_at as *const ::core::ffi::c_void,
    store::sift_store_ops_count as *const ::core::ffi::c_void,
    store::sift_store_ops_may_own as *const ::core::ffi::c_void,
    store::sift_store_ops_unregister as *const ::core::ffi::c_void,
    vis::sift_vis_end as *const ::core::ffi::c_void,
    vis::sift_vis_scope as *const ::core::ffi::c_void,
    vis::sift_vis_stream_end as *const ::core::ffi::c_void,
    vis_entry::sift_vis_begin as *const ::core::ffi::c_void,
    vis_entry::sift_vis_count as *const ::core::ffi::c_void,
    vis_entry::sift_vis_fetch as *const ::core::ffi::c_void,
    vis_entry::sift_vis_filter_mask as *const ::core::ffi::c_void,
    vis_entry::sift_vis_stream_begin as *const ::core::ffi::c_void,
]);
