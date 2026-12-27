pub mod meta;
pub mod meta_api;
pub mod meta_ops;
pub mod ops;
pub mod prims;
pub mod rel;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_rel: sift_pg_base::FnTable<27> =
    sift_pg_base::FnTable([
        meta::sift_col_meta_maybe_upgrade_24 as *const ::core::ffi::c_void,
        meta::sift_col_meta_upgrade_minor as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_copy_inline as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_init as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_init_fork as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_init_smgr as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_note_failure as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_recheck_version as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_set_probed as *const ::core::ffi::c_void,
        meta_api::sift_col_meta_shm as *const ::core::ffi::c_void,
        meta_ops::sift_col_meta_read as *const ::core::ffi::c_void,
        meta_ops::sift_col_meta_read_inline as *const ::core::ffi::c_void,
        meta_ops::sift_col_meta_read_now as *const ::core::ffi::c_void,
        rel::sift_f2_def_top_key as *const ::core::ffi::c_void,
        rel::sift_f2_holds_rows as *const ::core::ffi::c_void,
        rel::sift_f2_href_row_bounds as *const ::core::ffi::c_void,
        rel::sift_f2_href_tuple_bounds as *const ::core::ffi::c_void,
        rel::sift_f2_key_leaf as *const ::core::ffi::c_void,
        rel::sift_f2_key_of as *const ::core::ffi::c_void,
        rel::sift_f2_overflow_large_groups as *const ::core::ffi::c_void,
        rel::sift_f2_rel as *const ::core::ffi::c_void,
        rel::sift_f2_row as *const ::core::ffi::c_void,
        rel::sift_f2_scope_key_order as *const ::core::ffi::c_void,
        rel::sift_f2_stage_row as *const ::core::ffi::c_void,
        rel::sift_f2_value_cell as *const ::core::ffi::c_void,
        rel::sift_f2_write_row as *const ::core::ffi::c_void,
        rel::sift_part_spec_clone_options as *const ::core::ffi::c_void,
    ]);
