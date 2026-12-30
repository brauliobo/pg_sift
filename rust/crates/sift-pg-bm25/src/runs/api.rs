use super::{CRunReader, sift_rs_r3_runs_post_read};
use crate::host::unwrap_or_raise;
use core::ffi::c_void;
pub unsafe extern "C" fn runs_post_read(arg: *mut c_void, dst: *mut u8, cap: usize) -> usize {
    unwrap_or_raise(unsafe { sift_rs_r3_runs_post_read(arg.cast::<CRunReader>(), dst, cap) })
}
