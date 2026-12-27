use core::ffi::{CStr, c_char};
use core::fmt::Write;
use core::ptr;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_span_fail_msg(
    what: *const c_char,
    need: usize,
    have: usize,
    out: *mut c_char,
    cap: usize,
) {
    unsafe {
        if out.is_null() || cap == 0 {
            return;
        }
        let label = if what.is_null() {
            "?"
        } else {
            CStr::from_ptr(what).to_str().unwrap_or("?")
        };
        let mut msg = String::with_capacity(96);
        let _ = write!(
            msg,
            "corrupt data: a read of {label} needs {need} bytes, {have} are left"
        );
        let bytes = msg.as_bytes();
        let copy_len = bytes.len().min(cap - 1);
        ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), copy_len);
        *out.add(copy_len) = 0;
    }
}
