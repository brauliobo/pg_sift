#![cfg(all(feature = "host-pg", feature = "testing"))]

use core::{cell::Cell, ffi::c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg;

thread_local! {
    static FAIL: Cell<bool> = const { Cell::new(false) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pg_try_call(
    thunk: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if FAIL.replace(false) {
        // SAFETY: the host provides an exclusive error slot.
        unsafe { (*err).set(SiftStatus::ErrInvalidParam, "failed", "", "") };
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: the thunk's exclusive state is live for this invocation.
    unsafe { thunk(arg) };
    SiftStatus::Ok
}

use pg::{BufferLock, scope::BufferPin};
thread_local! {
    static EVENTS: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn event(id: i32) {
    EVENTS.with_borrow_mut(|events| events.push(id));
}

#[unsafe(no_mangle)]
extern "C" fn sift_pg_lock_buffer(_: i32, mode: i32) {
    event(mode);
}
#[unsafe(no_mangle)]
extern "C" fn ReleaseBuffer(id: i32) {
    event(-id);
}

#[test]
fn failed_lock_does_not_unlock_and_unwind_releases_pin_last() {
    let result = std::panic::catch_unwind(|| {
        // SAFETY: the test grants one unlocked pin for the duration of the closure.
        unsafe {
            BufferPin::with_pin(7, |pin| {
                assert!(pin.with_lock(BufferLock::UNLOCK, |_| ()).is_err());
                FAIL.set(true);
                assert!(pin.with_lock(BufferLock::SHARE, |_| ()).is_err());
                pin.with_lock(BufferLock::SHARE, |p| assert_eq!(p.id(), 7)).unwrap();
                pin.with_lock(BufferLock::EXCLUSIVE, |_| panic!("stop")).unwrap();
            });
        }
    });
    assert!(result.is_err());
    assert_eq!(EVENTS.take(), [1, 0, 2, 0, -7]);
}
