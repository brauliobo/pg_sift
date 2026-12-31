use crate::c::sift_host_alloc;
#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostRel;
use sift_abi::{HostMemCtx, SiftErrBuf};
#[cfg(feature = "host-pg")]
pub(crate) const OVF_PAYLOAD: u32 = (crate::abi::consts::SIFT_PAGE_PAYLOAD as u32) - crate::abi::consts::TBL_PAGE_INIT;
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) static sift_col_format_minor: c_int;
}
#[cfg(feature = "host-pg")]
pub(crate) fn active_lock_reload(
    rel: *mut HostRel,
    st: &crate::dml::core_orch::F1TblRel,
) -> Result<(), sift_host::SiftError> {
    use crate::abi::consts::EXCLUSIVE_LOCK;
    use crate::dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;
    let _ = crate::table::f2::pg::lock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
    st.reload_dir(rel);
    Ok(())
}
#[cfg(feature = "host-pg")]
pub(crate) fn active_lock_reload_dir(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<*const c_void, sift_host::SiftError> {
    // SAFETY: caller passes the live table state of `rel`.
    let st = unsafe { crate::dml::core_orch::F1TblRel::from_host(st) };
    active_lock_reload(rel, st)?;
    Ok(st.dir.get().cast())
}
#[cfg(feature = "host-pg")]
pub(crate) fn active_unlock(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    use crate::abi::consts::EXCLUSIVE_LOCK;
    use crate::dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;
    crate::table::f2::pg::unlock_page(rel, SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
    Ok(())
}
#[inline]
pub unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    let req = bytes.max(1);
    // SAFETY: caller upholds `sift_host_alloc` contract for `cx`.
    unsafe { sift_host_alloc(cx, core::ptr::null_mut(), req, 8, zero, &mut eb) }
}
