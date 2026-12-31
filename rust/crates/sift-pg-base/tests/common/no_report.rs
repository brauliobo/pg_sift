//! For a test program where no error of PostgreSQL can come up.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::AtomicPtr;

/// The test program counts as a backend.
#[unsafe(no_mangle)]
pub static MyProc: AtomicPtr<c_void> = AtomicPtr::new(ptr::dangling_mut());

#[unsafe(no_mangle)]
static mut sift_in_destructor: bool = false;

#[unsafe(no_mangle)]
extern "C" fn sift_pg_attach_report(_err: *mut c_void, _report: *const c_void, _parent: *mut c_void) {
    std::process::abort();
}
