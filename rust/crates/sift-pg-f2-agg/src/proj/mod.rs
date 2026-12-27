pub mod am;
pub mod ctx;
pub mod ctx_key;
pub mod host;
pub mod host_store;
pub mod merge;
pub mod ord;
pub mod ord_frontier;
pub mod ordered_tuples;
pub mod qual;
pub use ordered_tuples as ord_ops_ext;
pub mod qual_store;
pub mod sort;
pub mod sort_exec;
pub mod sort_ios;
pub mod sort_open;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_proj: sift_pg_base::FnTable<9> = sift_pg_base::FnTable([
    ctx_key::sift_agg_proj_ctx_choose as *const ::core::ffi::c_void,
    ctx_key::sift_agg_proj_served_gens as *const ::core::ffi::c_void,
    ctx_key::sift_proj_type_supported as *const ::core::ffi::c_void,
    ordered_tuples::sift_f2_call_part_sink as *const ::core::ffi::c_void,
    ordered_tuples::sift_f2_returned_tuple as *const ::core::ffi::c_void,
    ordered_tuples::sift_f2_scan_lead_range as *const ::core::ffi::c_void,
    qual_store::sift_f2_num64_cell as *const ::core::ffi::c_void,
    qual_store::sift_f2_num64_datum as *const ::core::ffi::c_void,
    qual_store::sift_f2_num64_exception_datum as *const ::core::ffi::c_void,
]);
