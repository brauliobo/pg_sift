pub mod col_opts;
pub mod entry;
pub mod leaf;
pub mod ops_upgrade;
pub mod opts;
pub mod opts_orch;
pub mod router;
pub mod util;
pub mod utility;
pub mod utility_ddl;
pub mod utility_pg;
pub mod vac;
pub mod vm_clear_orphan;
pub mod vm_recycle;
pub mod wal;
#[unsafe(no_mangle)]
pub static sift_vtbl_table_am: sift_pg_base::FnTable<20> = sift_pg_base::FnTable([
    leaf::sift_tbl_detoast_slot_tuple as *const ::core::ffi::c_void,
    leaf::sift_tbl_read_rows as *const ::core::ffi::c_void,
    leaf::sift_tbl_slot_old_key as *const ::core::ffi::c_void,
    router::sift_tbl_check as *const ::core::ffi::c_void,
    router::sift_tbl_is_f1_oid as *const ::core::ffi::c_void,
    router::sift_tbl_is_f2_oid as *const ::core::ffi::c_void,
    router::sift_tbl_open_verifiable as *const ::core::ffi::c_void,
    router::sift_tbl_ops_for_new as *const ::core::ffi::c_void,
    router::sift_tbl_ops_of_major as *const ::core::ffi::c_void,
    router::sift_tbl_require as *const ::core::ffi::c_void,
    utility::sift_concurrent_validation_arm as *const ::core::ffi::c_void,
    utility::sift_concurrent_validation_remember as *const ::core::ffi::c_void,
    utility::sift_concurrent_validation_start as *const ::core::ffi::c_void,
    utility::sift_tbl_defer_derived_build as *const ::core::ffi::c_void,
    utility::sift_tbl_track_reindex_build as *const ::core::ffi::c_void,
    vac::sift_tbl_f2_fold_col_deltas as *const ::core::ffi::c_void,
    vac::sift_tbl_vacuum_orphan_batch_take as *const ::core::ffi::c_void,
    wal::sift_tbl_check_publication as *const ::core::ffi::c_void,
    wal::sift_tbl_log_key as *const ::core::ffi::c_void,
    wal::sift_tbl_rmgr_active as *const ::core::ffi::c_void,
]);
