pub mod rel;
pub mod run;
pub mod run_write;
pub mod view;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_ks: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    rel::sift_rs_ks_drop_subxact as *const ::core::ffi::c_void,
    rel::sift_rs_ks_drop_unused as *const ::core::ffi::c_void,
    rel::sift_rs_ks_layout_xact as *const ::core::ffi::c_void,
    run::sift_rs_ks_is_store_rel as *const ::core::ffi::c_void,
    run::sift_rs_ks_run_cache_bytes as *const ::core::ffi::c_void,
    view::sift_rs_ks_cache_evict as *const ::core::ffi::c_void,
    view::sift_rs_ks_cache_oldest as *const ::core::ffi::c_void,
]);
