pub mod chunk_api;
pub mod host;
pub mod host_ops;
pub mod tramps;
pub mod write_stream;
pub use chunk_api as tramps_b;
#[unsafe(no_mangle)]
pub static sift_vtbl_col_gran: sift_pg_base::FnTable<17> = sift_pg_base::FnTable([
    chunk_api::sift_granule_open_part as *const ::core::ffi::c_void,
    chunk_api::sift_part_granule_dir as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_granule as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_granule_cols as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_granule_into as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_nonnull_rows as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_tids as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_tstride as *const ::core::ffi::c_void,
    chunk_api::sift_part_read_vers as *const ::core::ffi::c_void,
    chunk_api::sift_range_zone_read as *const ::core::ffi::c_void,
    tramps::sift_dict_pred_prepare as *const ::core::ffi::c_void,
    tramps::sift_granule_filter_compressed_live_ex as *const ::core::ffi::c_void,
    tramps::sift_lazy_granule_load as *const ::core::ffi::c_void,
    tramps::sift_lazy_granule_load_framed as *const ::core::ffi::c_void,
    tramps::sift_lazy_granule_open_batch as *const ::core::ffi::c_void,
    tramps::sift_lazy_granule_open_desc as *const ::core::ffi::c_void,
    tramps::sift_part_rows_in_memory as *const ::core::ffi::c_void,
]);
