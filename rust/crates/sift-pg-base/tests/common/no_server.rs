//! For a test program without a server: it makes no memory context, and no error of PostgreSQL can come up.

#[path = "no_report.rs"]
pub mod no_report;

use core::ffi::c_void;

#[unsafe(no_mangle)]
extern "C" fn MemoryContextReset(_context: *mut c_void) {
    std::process::abort();
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextDelete(_context: *mut c_void) {
    std::process::abort();
}
