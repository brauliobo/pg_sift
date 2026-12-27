pub use sift_pg_core::sys::root::col::abi;
pub mod cluster;
pub mod dictcache;
pub mod dictcache_api;
pub mod jsonb;
pub mod names;
pub mod names_text;
pub mod shape;
pub use sift_pg_core::sys::root::col::{source_fold, suggest};
pub mod types;
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_root_col: sift_pg_base::FnTable<25> = sift_pg_base::FnTable([
    cluster::sift_col_emit_clustering_row as *const ::core::ffi::c_void,
    cluster::sift_col_leaf_clustering as *const ::core::ffi::c_void,
    jsonb::sift_col_shred_keep_payloads as *const ::core::ffi::c_void,
    jsonb::sift_col_shred_reset_keys as *const ::core::ffi::c_void,
    shape::sift_col_shape_apply as *const ::core::ffi::c_void,
    shape::sift_col_shape_test as *const ::core::ffi::c_void,
    shape::sift_col_shape_values as *const ::core::ffi::c_void,
    types::sift_col_datum_values as *const ::core::ffi::c_void,
    types::sift_col_datum_values_att as *const ::core::ffi::c_void,
    types::sift_col_def_typid as *const ::core::ffi::c_void,
    types::sift_col_int_datum as *const ::core::ffi::c_void,
    types::sift_col_interval_lanes as *const ::core::ffi::c_void,
    types::sift_col_is_array_type as *const ::core::ffi::c_void,
    types::sift_col_key_numeric as *const ::core::ffi::c_void,
    types::sift_col_lanes_interval as *const ::core::ffi::c_void,
    types::sift_col_leaf_path as *const ::core::ffi::c_void,
    types::sift_col_leaf_type as *const ::core::ffi::c_void,
    types::sift_col_nan_numeric as *const ::core::ffi::c_void,
    types::sift_col_numeric_image as *const ::core::ffi::c_void,
    types::sift_col_numeric_leaf_key as *const ::core::ffi::c_void,
    types::sift_col_numeric_scale as *const ::core::ffi::c_void,
    types::sift_col_numeric_wide_key as *const ::core::ffi::c_void,
    types::sift_col_type_of_oid as *const ::core::ffi::c_void,
    types::sift_col_values_datum as *const ::core::ffi::c_void,
    types::sift_col_w128_numeric as *const ::core::ffi::c_void,
]);
