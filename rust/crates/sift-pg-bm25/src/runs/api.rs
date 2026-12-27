use super::{CRunReader, sift_rs_r3_runs_post_read};
use crate::host::pg_raise_err;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
#[inline]
fn raise_if_err(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { pg_raise_err(st, eb) };
    }
}
pub unsafe extern "C" fn runs_post_read(arg: *mut c_void, dst: *mut u8, cap: usize) -> usize {
    unsafe {
        let mut n = 0usize;
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_r3_runs_post_read(arg.cast::<CRunReader>(), dst, cap, &mut n, &mut eb);
        raise_if_err(st, &eb);
        n
    }
}
