use crate::c::{sift_host_check_interrupts, sift_host_interrupt_pending};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[inline]
pub fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    #[cfg(feature = "host-pg")]
    {
        crate::guard::err_from_buf(st, eb)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        SiftError::from_err_buf(st, eb)
    }
}
#[inline]
pub fn check_status(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    st.into_result().map_err(|err| err_from_buf(err, eb))
}
#[inline]
pub fn pg_try(f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        crate::guard::call_host(|eb| f(eb as *mut SiftErrBuf))
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let mut eb = SiftErrBuf::default();
        let st = f(&mut eb);
        check_status(st, &eb)
    }
}
#[inline]
pub fn check_interrupts() -> Result<(), SiftError> {
    unsafe {
        if !sift_host_interrupt_pending() {
            return Ok(());
        }
        pg_try(|eb| sift_host_check_interrupts(eb))
    }
}
