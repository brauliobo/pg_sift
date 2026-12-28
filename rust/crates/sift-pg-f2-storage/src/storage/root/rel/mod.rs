pub mod meta;
pub mod meta_api;
pub mod meta_ops;
pub mod ops;
pub mod prims;
pub mod rel;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_rel: sift_pg_base::FnTable<27> =
    sift_pg_base::FnTable([
        meta::sift_col_meta_maybe_upgrade_24 as *const (),
        meta::sift_col_meta_upgrade_minor as *const (),
        meta_api::sift_col_meta_copy_inline as *const (),
        meta_api::sift_col_meta_init as *const (),
        meta_api::sift_col_meta_init_fork as *const (),
        meta_api::sift_col_meta_init_smgr as *const (),
        meta_api::sift_col_meta_note_failure as *const (),
        meta_api::sift_col_meta_recheck_version as *const (),
        meta_api::sift_col_meta_set_probed as *const (),
        meta_api::sift_col_meta_shm as *const (),
        meta_ops::sift_col_meta_read as *const (),
        meta_ops::sift_col_meta_read_inline as *const (),
        meta_ops::sift_col_meta_read_now as *const (),
        rel::sift_f2_def_top_key as *const (),
        rel::sift_f2_holds_rows as *const (),
        rel::sift_f2_href_row_bounds as *const (),
        rel::sift_f2_href_tuple_bounds as *const (),
        rel::sift_f2_key_leaf as *const (),
        rel::sift_f2_key_of as *const (),
        rel::sift_f2_overflow_large_groups as *const (),
        rel::sift_f2_rel as *const (),
        rel::sift_f2_row as *const (),
        rel::sift_f2_scope_key_order as *const (),
        rel::sift_f2_stage_row as *const (),
        rel::sift_f2_value_cell as *const (),
        rel::sift_f2_write_row as *const (),
        rel::sift_part_spec_clone_options as *const (),
    ]);
