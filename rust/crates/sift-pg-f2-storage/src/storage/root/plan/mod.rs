pub mod choices;
pub mod cluster;
pub mod connect;
pub mod cost;
mod cost_host;
pub mod order;
mod prims;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_plan: sift_pg_base::FnTable<5> =
    sift_pg_base::FnTable([
        connect::sift_f2_connect_build as *const ::core::ffi::c_void,
        connect::sift_f2_connect_resolve as *const ::core::ffi::c_void,
        order::sift_col_sample_collect as *const ::core::ffi::c_void,
        order::sift_col_sample_visit as *const ::core::ffi::c_void,
        order::sift_f2_resolve_auto as *const ::core::ffi::c_void,
    ]);
