use core::ffi::c_void;

#[derive(Clone, Copy, Default)]
struct HostCallback {
    function: *const c_void,
    argument: *mut c_void,
}

impl HostCallback {
    unsafe fn from_raw(function: *const c_void, argument: *mut c_void) -> Self {
        Self { function, argument }
    }
}

#[derive(Default)]
struct PointCallbacks {
    live: *mut c_void,
    accept: *const c_void,
    remap: *const c_void,
    check: *const c_void,
    packed: *mut c_void,
    argument: *mut c_void,
}

#[derive(Clone, Copy)]
enum GranuleLoader {
    Cache,
    Host(*mut c_void),
}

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
pub static sift_vtbl_f2_storage_storage_root_scan: sift_pg_base::FnTable<4> = sift_pg_base::FnTable([
    par::sift_f2_par_plan_build as *const (),
    par::sift_f2_par_plan_stream as *const (),
    pin_slot::sift_pin_slot_filter_a as *const (),
    pin_slot::sift_pin_win_json as *const (),
]);
