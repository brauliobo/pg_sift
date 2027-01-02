pub mod choices;
pub mod cluster;
pub mod connect;
pub mod cost;
pub(super) mod cost_host;
pub mod order;
mod prims;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_plan: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([connect::sift_f2_connect_build as *const (), order::sift_col_sample_visit as *const ()]);
