pub mod am;
pub mod ctx;
pub mod ctx_key;
pub mod heap;
pub mod host;
pub mod host_store;
pub mod merge;
pub mod node;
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
pub mod top_rows;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_agg_proj: sift_pg_base::FnTable<9> = sift_pg_base::FnTable([
    ctx_key::sift_agg_proj_ctx_choose as *const (),
    ctx_key::sift_agg_proj_served_gens as *const (),
    ctx_key::sift_proj_type_supported as *const (),
    ordered_tuples::sift_f2_call_part_sink as *const (),
    ordered_tuples::sift_f2_returned_tuple as *const (),
    ordered_tuples::sift_f2_scan_lead_range as *const (),
    qual_store::sift_f2_num64_cell as *const (),
    qual_store::sift_f2_num64_datum as *const (),
    qual_store::sift_f2_num64_exception_datum as *const (),
]);
