pub mod api_cache;
pub mod api_ddl;
pub mod api_dml_scan;
pub mod api_slot_vac;
pub mod ast;
pub mod blob;
pub mod chain_cache;
pub mod ddl;
pub mod defaults_paths;
pub mod dml;
pub mod engines;
pub mod gcache;
pub mod gcache_fb;
pub mod leaf;
pub mod leaf_fast;
pub mod mvcc;
pub mod ops_vtable;
pub mod page_sample;
pub mod pend_probe;
pub mod pg;
pub mod scan_prune;
pub mod slot_fetch;
pub mod tuple;
pub mod vac_dml_scan;
pub mod vacuum;
pub mod vm;
#[unsafe(no_mangle)]
pub static sift_vtbl_table_f2: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    api_ddl::sift_tbl_f2_flush_all_slabs as *const ::core::ffi::c_void,
    api_ddl::sift_tbl_f2_paths_ready as *const ::core::ffi::c_void,
    api_ddl::sift_tbl_v2_init as *const ::core::ffi::c_void,
    api_cache::sift_tbl_f2_pending_index_head as *const ::core::ffi::c_void,
    api_cache::sift_tbl_f2_vis_begin as *const ::core::ffi::c_void,
    vm::sift_tbl_vm_orphan_prep_reaped as *const ::core::ffi::c_void,
    vm::sift_vm_horizon_xid as *const ::core::ffi::c_void,
]);
