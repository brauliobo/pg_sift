pub mod lane;
pub mod live;
pub mod live2;
pub mod live_repair;
pub mod ops;
pub mod write;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_lane: sift_pg_base::FnTable<7> = sift_pg_base::FnTable([
    lane::sift_lane_init_page as *const ::core::ffi::c_void,
    lane::sift_lane_npages as *const ::core::ffi::c_void,
    write::sift_lane_alter_refuse as *const ::core::ffi::c_void,
    write::sift_lane_grow as *const ::core::ffi::c_void,
    write::sift_lane_lock_tail as *const ::core::ffi::c_void,
    write::sift_lane_read_header as *const ::core::ffi::c_void,
    write::sift_lane_read_locked as *const ::core::ffi::c_void,
]);
