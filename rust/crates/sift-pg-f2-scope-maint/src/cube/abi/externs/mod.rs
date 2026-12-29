pub(crate) mod build;
pub(crate) mod core;
pub(crate) mod cube;
pub(crate) mod cube_bld;
pub(crate) mod merge;
pub(crate) mod refresh;
#[inline]
pub(super) unsafe fn host_out<T: Default>(
    out: &mut T,
    f: impl FnOnce(&mut T, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut val = T::default();
        let st = f(&mut val, err);
        if st == sift_abi::SiftStatus::Ok {
            *out = val;
        }
        st
    })
}
#[inline]
pub(super) unsafe fn host_out_or<T: Default>(
    out: &mut T,
    fallback: T,
    f: impl FnOnce(&mut T, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut val = T::default();
        let st = f(&mut val, err);
        *out = if st == sift_abi::SiftStatus::Ok {
            val
        } else {
            fallback
        };
        st
    })
}
