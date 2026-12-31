//! A handle stands for an object that C and PostgreSQL change while Rust holds a reference to it.

use sift_abi::HostRel;

#[inline(never)]
fn write(object: &HostRel, value: u64) {
    // SAFETY: the test passes a handle of a `u64`.
    unsafe { core::ptr::from_ref(object).cast_mut().cast::<u64>().write(value) };
}

#[test]
fn a_write_through_a_handle_is_kept() {
    let mut object = 0u64;
    // SAFETY: the object lives until the end of the test, and only the handle reaches it here.
    write(unsafe { &*(&raw mut object).cast::<HostRel>() }, 7);
    assert_eq!(object, 7);
}
