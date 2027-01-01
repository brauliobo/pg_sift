#![cfg(feature = "host-pg")]
#[path = "common/no_server.rs"]
mod no_server;

use core::cell::Cell;
use core::ffi::c_void;
use sift_abi::SiftStatus;
use sift_pg_base::pg::guarded;

thread_local! {
    static TRANSACTION: Cell<bool> = const { Cell::new(false) };
    static LOOKUPS: Cell<u32> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
extern "C-unwind" fn IsTransactionState() -> bool {
    TRANSACTION.get()
}

#[unsafe(no_mangle)]
extern "C-unwind" fn get_opcode(operator: u32) -> u32 {
    LOOKUPS.set(LOOKUPS.get() + 1);
    operator + 1
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sift_guard(
    body: unsafe extern "C-unwind" fn(*mut c_void),
    arg: *mut c_void,
    _: *mut c_void,
) -> SiftStatus {
    // SAFETY: the guard passes a body with its own live argument.
    unsafe { body(arg) };
    SiftStatus::Ok
}

#[test]
fn a_lookup_needs_a_transaction() {
    assert!(guarded::get_opcode(96).is_err());
    assert_eq!(LOOKUPS.get(), 0);
    TRANSACTION.set(true);
    assert_eq!(guarded::get_opcode(96).ok(), Some(97));
    assert_eq!(LOOKUPS.get(), 1);
}
