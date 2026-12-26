//! Portable span bounds-failure message formatter backing `sift_span_fail` (replacing `src/core/span.c`).

use core::ffi::{CStr, c_char};
use core::fmt::Write;
use core::ptr;

/// Formats the corruption message for `sift_span_fail` into `out[0..cap]`.
///
/// The C host trampoline calls this before invoking `SIFT_DAMAGE_DATA`, ensuring
/// zero `longjmp` through Rust stack frames.
///
/// # Safety
/// `what` must be null or a NUL-terminated C string; `out` must be writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_span_fail_msg(
    what: *const c_char,
    need: usize,
    have: usize,
    out: *mut c_char,
    cap: usize,
) {
    if out.is_null() || cap == 0 {
        return;
    }
    let label = if what.is_null() {
        "?"
    } else {
        // SAFETY: caller passes a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(what) }.to_str().unwrap_or("?")
    };
    let mut msg = String::with_capacity(96);
    let _ = write!(
        msg,
        "corrupt data: a read of {label} needs {need} bytes, {have} are left"
    );
    let bytes = msg.as_bytes();
    let copy_len = bytes.len().min(cap - 1);
    // SAFETY: `out` has `cap` writable bytes and `copy_len < cap`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), copy_len);
        *out.add(copy_len) = 0;
    }
}
