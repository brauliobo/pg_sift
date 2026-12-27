pub mod hear;
pub mod host;
pub mod swap;
#[unsafe(no_mangle)]
pub static sift_vtbl_col_track: sift_pg_base::FnTable<8> = sift_pg_base::FnTable([
    host::sift_col_hear_lock_briefly as *const ::core::ffi::c_void,
    host::sift_col_open_heap_briefly as *const ::core::ffi::c_void,
    host::sift_col_swap_origin as *const ::core::ffi::c_void,
    host::sift_col_track_awaits_update as *const ::core::ffi::c_void,
    host::sift_col_track_trigger_index as *const ::core::ffi::c_void,
    swap::sift_col_ric_origin as *const ::core::ffi::c_void,
    swap::sift_rs_col_hear_swap_xact as *const ::core::ffi::c_void,
    swap::sift_rs_col_ric_clear as *const ::core::ffi::c_void,
]);
