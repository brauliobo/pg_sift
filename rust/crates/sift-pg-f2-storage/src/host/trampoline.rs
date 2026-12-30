use super::*;
#[inline]
pub unsafe fn host_try_unit<F: FnOnce() + Copy>(err: &mut SiftErrBuf, f: F) -> SiftStatus {
    unsafe { sift_pg_base::pg::pg_try_eb(err, f) }
}
