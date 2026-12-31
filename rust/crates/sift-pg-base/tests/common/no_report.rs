//! For a test program where no error of PostgreSQL can come up.

use core::ffi::c_void;

#[unsafe(no_mangle)]
static mut sift_in_destructor: bool = false;

#[unsafe(no_mangle)]
extern "C" fn sift_pg_attach_report(_err: *mut c_void, _report: *const c_void, _parent: *mut c_void) {
    std::process::abort();
}
