pub mod reader_exports;
pub mod segment_exports;
pub use reader_exports as b3_exports;
pub mod arena_sort;
pub mod expression_hooks;
pub mod helpers;
pub mod maintenance_callbacks;
pub mod ops_vtables;
pub mod predicate_hooks;
pub mod reader_hooks;
pub mod reader_vtables;
pub mod rollup_callbacks;
pub mod scan_open;
pub mod scan_visibility;
pub mod scope_pairs;
pub mod segment_callbacks;
pub mod segment_hooks;
pub mod sort_hooks;
pub mod write_buffer_exports;
pub mod write_buffer_hooks;
pub use rollup_callbacks as leaf_b3;
pub(crate) mod pg;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_leaf: sift_pg_base::FnTable<30> = sift_pg_base::FnTable([
    reader_exports::sift_col_begin as *const ::core::ffi::c_void,
    reader_exports::sift_col_read as *const ::core::ffi::c_void,
    reader_exports::sift_col_rescan as *const ::core::ffi::c_void,
    reader_exports::sift_f1_idx_scope_stats as *const ::core::ffi::c_void,
    reader_exports::sift_f1_par_plan as *const ::core::ffi::c_void,
    reader_exports::sift_f1_source_range as *const ::core::ffi::c_void,
    reader_exports::sift_scope_columns as *const ::core::ffi::c_void,
    reader_exports::sift_scope_groups as *const ::core::ffi::c_void,
    reader_exports::sift_scope_members as *const ::core::ffi::c_void,
    reader_exports::unit_pages_allvisible as *const ::core::ffi::c_void,
    reader_vtables::sift_f1_idx_layout as *const ::core::ffi::c_void,
    reader_vtables::sift_f1_idx_stats as *const ::core::ffi::c_void,
    segment_exports::sift_col_dict_full as *const ::core::ffi::c_void,
    segment_exports::sift_col_dir_read as *const ::core::ffi::c_void,
    segment_exports::sift_col_dir_read_families as *const ::core::ffi::c_void,
    segment_exports::sift_col_dir_read_segs as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_decode_unit_leaves as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_dirty as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_live_dead as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_net_build as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_net_due as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_net_has as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_unit_room as *const ::core::ffi::c_void,
    segment_exports::sift_cseg_zone as *const ::core::ffi::c_void,
    write_buffer_exports::sift_cwbuf_append as *const ::core::ffi::c_void,
    write_buffer_exports::sift_cwbuf_arena_gc as *const ::core::ffi::c_void,
    write_buffer_exports::sift_cwbuf_flush as *const ::core::ffi::c_void,
    write_buffer_exports::sift_cwbuf_pend as *const ::core::ffi::c_void,
    write_buffer_exports::sift_cwbuf_pending as *const ::core::ffi::c_void,
    write_buffer_exports::sift_cwbuf_summary as *const ::core::ffi::c_void,
]);
