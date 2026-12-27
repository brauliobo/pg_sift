pub use sift_pg_core::sys::runtime::arena;
pub mod codec;
pub mod codec_bridge_worker;
pub use sift_pg_core::sys::runtime::{
    cpu_api, maint, pacer, qset, quarantine, shm_budget, shm_morsel, shm_par, spool,
};
pub mod stream;
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_runtime: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    codec::sift_cc_decode_strs_dict as *const ::core::ffi::c_void,
    codec::sift_cc_decode_strs_into as *const ::core::ffi::c_void,
    codec::sift_cc_strs_bytes as *const ::core::ffi::c_void,
    stream::sift_sw_align as *const ::core::ffi::c_void,
    stream::sift_wt_write_seghdr as *const ::core::ffi::c_void,
]);
