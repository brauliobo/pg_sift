#![cfg(all(feature = "host-pg", feature = "testing"))]

#[path = "common/no_server.rs"]
mod no_server;

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{guard, while_library_starts};

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sift_guard(
    body: unsafe extern "C-unwind" fn(*mut c_void),
    arg: *mut c_void,
    _: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the guard passes a body with its own live argument.
    unsafe { body(arg) };
    SiftStatus::Ok
}

#[test]
fn the_guard_runs_nothing_without_a_backend_except_the_start_of_the_library() {
    let runs = Cell::new(0);
    let count = || guard(|| runs.set(runs.get() + 1));
    assert!(count().is_ok());

    let backend = no_server::no_report::MyProc.swap(ptr::null_mut(), Ordering::Relaxed);
    let refused = count().expect_err("no backend runs");
    assert_eq!(runs.get(), 1);
    assert!(format!("{refused:?}").contains("not a backend"));

    // SAFETY: the body only counts.
    unsafe { while_library_starts(|| assert!(count().is_ok())) };
    assert!(count().is_err());

    no_server::no_report::MyProc.store(backend, Ordering::Relaxed);
    assert!(count().is_ok());
    assert_eq!(runs.get(), 3);
}
