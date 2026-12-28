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
    directory_exports::sift_dir_free as *const (),
    directory_exports::sift_dir_pin as *const (),
    directory_exports::sift_dir_publish as *const (),
    directory_exports::sift_dir_version_peek as *const (),
    directory_exports::sift_freelist_walk as *const (),
    directory_exports::sift_store_free_stats as *const (),
    directory_exports::sift_store_meta_has_flag as *const (),
    directory_exports::sift_store_removable as *const (),
    eng::sift_col_unit_net_rows as *const (),
    eng::sift_colk_aim_rows as *const (),
    eng::sift_colk_first_unit as *const (),
    eng::sift_colk_heap_sbs as *const (),
    eng::sift_colk_rows_within as *const (),
    eng::sift_colk_segment_bound as *const (),
    eng::sift_colk_slice_bounds as *const (),
    eng::sift_colk_unit_head as *const (),
    eng::sift_dir_parts_read as *const (),
    eng::sift_f1_rel_close as *const (),
    eng::sift_f1_rel_open as *const (),
    eng::sift_f1_tbl_owns as *const (),
    eng::sift_scope_paid as *const (),
    eng_tbl::sift_col_key_range as *const (),
    eng_tbl::sift_col_key_range_by as *const (),
    eng_tbl::sift_col_maint_tick as *const (),
    eng_tbl::sift_col_track_made as *const (),
    eng_tbl::sift_col_track_made_before as *const (),
    eng_tbl::sift_f1_src_bridge_begin as *const (),
    eng_tbl::sift_f1_src_bridge_unit as *const (),
    eng_tbl::sift_tbl_load_vblock_in as *const (),
    eng_tbl::sift_tbl_lock_page as *const (),
    eng_tbl::sift_tbl_net_refresh as *const (),
    space_ops::sift_maint_file_is_new as *const (),
    space_ops::sift_maint_online_fallback as *const (),
    space_ops::sift_maint_standby_streams as *const (),
    abi::lock_meta as *const (),
    abi::sift_dir_version as *const (),
    abi::store_update as *const (),
    entry::alloc_blocks as *const (),
    entry::alloc_blocks_below as *const (),
    entry::sift_dirchain_parts as *const (),
    entry::sift_dirchain_read as *const (),
    entry::sift_f1_verify_run as *const (),
    entry::sift_maint_buffer_above_shrink as *const (),
    entry::sift_maint_cut_released as *const (),
    entry::sift_maint_orphan_sweep as *const (),
    entry::sift_maint_report_fallback as *const (),
    entry::sift_maint_shrink as *const (),
    entry::sift_maint_shrink_target as *const (),
    entry::sift_maint_space_budget as *const (),
    entry::sift_maint_space_rounds as *const (),
    entry::sift_store_meta_peek as *const (),
    entry::sift_store_new_gen as *const (),
    entry::sift_store_rekey_layout as *const (),
]);
