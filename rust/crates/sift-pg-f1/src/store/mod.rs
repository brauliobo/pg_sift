pub mod abi;
pub mod dirchain;
pub mod dirchain_memo;
pub mod dirchain_write;
pub mod eng;
pub mod eng_tbl;
pub mod entry;
pub mod fl;
pub mod freelist;
pub mod freelist_ops;
pub mod host;
pub mod host_syms;
pub mod inspect;
pub mod inspect_maint;
pub mod inspect_ops;
pub mod ops;
pub mod relation_hooks;
pub mod relocate;
pub mod shims;
pub mod shrink_layout;
pub mod space;
pub mod space_ops;
pub mod space_relocation;
pub mod upd;
pub mod upd_run;
pub use space_relocation as space_ops_ext;
pub mod directory_exports;
pub mod space_steps;
pub mod store;
pub use directory_exports as store_abi2;
pub mod types;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_store: sift_pg_base::FnTable<53> = sift_pg_base::FnTable([
    directory_exports::sift_dir_free as *const ::core::ffi::c_void,
    directory_exports::sift_dir_pin as *const ::core::ffi::c_void,
    directory_exports::sift_dir_publish as *const ::core::ffi::c_void,
    directory_exports::sift_dir_version_peek as *const ::core::ffi::c_void,
    directory_exports::sift_freelist_walk as *const ::core::ffi::c_void,
    directory_exports::sift_store_free_stats as *const ::core::ffi::c_void,
    directory_exports::sift_store_meta_has_flag as *const ::core::ffi::c_void,
    directory_exports::sift_store_removable as *const ::core::ffi::c_void,
    eng::sift_col_unit_net_rows as *const ::core::ffi::c_void,
    eng::sift_colk_aim_rows as *const ::core::ffi::c_void,
    eng::sift_colk_first_unit as *const ::core::ffi::c_void,
    eng::sift_colk_heap_sbs as *const ::core::ffi::c_void,
    eng::sift_colk_rows_within as *const ::core::ffi::c_void,
    eng::sift_colk_segment_bound as *const ::core::ffi::c_void,
    eng::sift_colk_slice_bounds as *const ::core::ffi::c_void,
    eng::sift_colk_unit_head as *const ::core::ffi::c_void,
    eng::sift_dir_parts_read as *const ::core::ffi::c_void,
    eng::sift_f1_rel_close as *const ::core::ffi::c_void,
    eng::sift_f1_rel_open as *const ::core::ffi::c_void,
    eng::sift_f1_tbl_owns as *const ::core::ffi::c_void,
    eng::sift_scope_paid as *const ::core::ffi::c_void,
    eng_tbl::sift_col_key_range as *const ::core::ffi::c_void,
    eng_tbl::sift_col_key_range_by as *const ::core::ffi::c_void,
    eng_tbl::sift_col_maint_tick as *const ::core::ffi::c_void,
    eng_tbl::sift_col_track_made as *const ::core::ffi::c_void,
    eng_tbl::sift_col_track_made_before as *const ::core::ffi::c_void,
    eng_tbl::sift_f1_src_bridge_begin as *const ::core::ffi::c_void,
    eng_tbl::sift_f1_src_bridge_unit as *const ::core::ffi::c_void,
    eng_tbl::sift_tbl_load_vblock_in as *const ::core::ffi::c_void,
    eng_tbl::sift_tbl_lock_page as *const ::core::ffi::c_void,
    eng_tbl::sift_tbl_net_refresh as *const ::core::ffi::c_void,
    space_ops::sift_maint_file_is_new as *const ::core::ffi::c_void,
    space_ops::sift_maint_online_fallback as *const ::core::ffi::c_void,
    space_ops::sift_maint_standby_streams as *const ::core::ffi::c_void,
    abi::lock_meta as *const ::core::ffi::c_void,
    abi::sift_dir_version as *const ::core::ffi::c_void,
    abi::store_update as *const ::core::ffi::c_void,
    entry::alloc_blocks as *const ::core::ffi::c_void,
    entry::alloc_blocks_below as *const ::core::ffi::c_void,
    entry::sift_dirchain_parts as *const ::core::ffi::c_void,
    entry::sift_dirchain_read as *const ::core::ffi::c_void,
    entry::sift_f1_verify_run as *const ::core::ffi::c_void,
    entry::sift_maint_buffer_above_shrink as *const ::core::ffi::c_void,
    entry::sift_maint_cut_released as *const ::core::ffi::c_void,
    entry::sift_maint_orphan_sweep as *const ::core::ffi::c_void,
    entry::sift_maint_report_fallback as *const ::core::ffi::c_void,
    entry::sift_maint_shrink as *const ::core::ffi::c_void,
    entry::sift_maint_shrink_target as *const ::core::ffi::c_void,
    entry::sift_maint_space_budget as *const ::core::ffi::c_void,
    entry::sift_maint_space_rounds as *const ::core::ffi::c_void,
    entry::sift_store_meta_peek as *const ::core::ffi::c_void,
    entry::sift_store_new_gen as *const ::core::ffi::c_void,
    entry::sift_store_rekey_layout as *const ::core::ffi::c_void,
]);
