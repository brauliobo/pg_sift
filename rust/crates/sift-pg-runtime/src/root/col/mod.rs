pub use sift_pg_core::sys::root::col::abi;
pub mod cluster;
pub mod dictcache;
pub mod dictcache_api;
pub mod jsonb;
pub mod names;
pub mod names_text;
pub mod shape;
pub use sift_pg_core::sys::root::col::{sift_rs_srcfold_and_gate, suggest};
pub mod types;
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_root_col: sift_pg_base::FnTable<25> = sift_pg_base::FnTable([
    cluster::sift_col_emit_clustering_row as *const (),
    cluster::sift_col_leaf_clustering as *const (),
    jsonb::sift_col_shred_keep_payloads as *const (),
    jsonb::sift_col_shred_reset_keys as *const (),
    shape::sift_col_shape_apply as *const (),
    shape::sift_col_shape_test as *const (),
    shape::sift_col_shape_values as *const (),
    types::sift_col_datum_values as *const (),
    types::sift_col_datum_values_att as *const (),
    types::sift_col_def_typid as *const (),
    types::sift_col_int_datum as *const (),
    types::sift_col_interval_lanes as *const (),
    types::sift_col_is_array_type as *const (),
    types::sift_col_key_numeric as *const (),
    types::sift_col_lanes_interval as *const (),
    types::sift_col_leaf_path as *const (),
    types::sift_col_leaf_type as *const (),
    types::sift_col_nan_numeric as *const (),
    types::sift_col_numeric_image as *const (),
    types::sift_col_numeric_leaf_key as *const (),
    types::sift_col_numeric_scale as *const (),
    types::sift_col_numeric_wide_key as *const (),
    types::sift_col_type_of_oid as *const (),
    types::sift_col_values_datum as *const (),
    types::sift_col_w128_numeric as *const (),
]);
