mod loc;
pub mod locate;
pub mod locate_ops;
mod morsel;
pub mod par;
pub mod par_host;
mod parallel;
mod pin_prims;
pub mod pin_slot;
pub mod pin_win;
mod prims;
mod slab;
pub mod slab_view;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_root_scan: sift_pg_base::FnTable<13> =
    sift_pg_base::FnTable([
        par::sift_f2_par_plan_build as *const ::core::ffi::c_void,
        par::sift_f2_par_plan_stream as *const ::core::ffi::c_void,
        par::sift_f2_scan_morsel as *const ::core::ffi::c_void,
        par::sift_f2_scan_morsel_begin as *const ::core::ffi::c_void,
        par::sift_f2_stream_parts as *const ::core::ffi::c_void,
        par::sift_f2_stream_ref as *const ::core::ffi::c_void,
        pin_slot::sift_pin_slot_filter_a as *const ::core::ffi::c_void,
        pin_slot::sift_pin_win_drain as *const ::core::ffi::c_void,
        pin_slot::sift_pin_win_end as *const ::core::ffi::c_void,
        pin_slot::sift_pin_win_json as *const ::core::ffi::c_void,
        slab_view::sift_f2_parallel_view as *const ::core::ffi::c_void,
        slab_view::sift_f2_slab_desc_read as *const ::core::ffi::c_void,
        slab_view::sift_f2_slab_view as *const ::core::ffi::c_void,
    ]);
