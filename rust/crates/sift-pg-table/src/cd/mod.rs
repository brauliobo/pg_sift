pub mod api;
pub mod api_io;
pub mod bridge;
pub mod compact;
pub mod delta_events;
pub mod dir_cov;
pub mod dir_cov_pg;
pub mod dir_io;
pub mod disk;
pub mod epq;
pub mod exec;
pub mod flush;
pub mod fold;
pub mod fold_engine;
pub mod fold_idx;
pub mod fold_orch;
pub mod fold_store;
pub mod foreign;
pub mod gc_orch;
pub mod io;
pub mod maint;
pub mod maint_orch;
pub mod mapcache;
pub mod mapcache_ops;
pub mod orch;
pub mod point;
pub mod scan;
pub mod trail;
pub mod watch;
pub mod xlog;
pub use delta_events as api_ext;
#[unsafe(no_mangle)]
pub static sift_vtbl_table_cd: sift_pg_base::FnTable<14> = sift_pg_base::FnTable([
    api::sift_cddir_chain_entries_cov as *const ::core::ffi::c_void,
    api::sift_cddir_chain_read as *const ::core::ffi::c_void,
    api::sift_cddir_xlog_append_redo as *const ::core::ffi::c_void,
    api::sift_col_delta_append_redo as *const ::core::ffi::c_void,
    api::sift_col_delta_check as *const ::core::ffi::c_void,
    api::sift_par_cdview_append as *const ::core::ffi::c_void,
    api_io::sift_col_delta_data_head as *const ::core::ffi::c_void,
    api_io::sift_col_delta_head_mask as *const ::core::ffi::c_void,
    api_io::sift_col_delta_load_map_pruned as *const ::core::ffi::c_void,
    api_io::sift_col_delta_load_part_map_view as *const ::core::ffi::c_void,
    api_io::sift_col_delta_part_att_bloom as *const ::core::ffi::c_void,
    api_io::sift_col_delta_read_captured_chain as *const ::core::ffi::c_void,
    xlog::sift_cddir_xlog_append_desc as *const ::core::ffi::c_void,
    xlog::sift_col_delta_append_desc as *const ::core::ffi::c_void,
]);
