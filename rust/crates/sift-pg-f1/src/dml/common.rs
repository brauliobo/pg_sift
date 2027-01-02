use crate::c::sift_host_alloc;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use sift_abi::HostRel;
use sift_abi::{HostMemCtx, SiftErrBuf};
#[cfg(feature = "host-pg")]
pub(crate) const OVF_PAYLOAD: u32 = (crate::abi::consts::SIFT_PAGE_PAYLOAD as u32) - crate::abi::consts::TBL_PAGE_INIT;
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) safe static sift_col_format_minor: c_int;
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn maint_unlock(rel: &HostRel) {
    unsafe { crate::table::f2::pg::sift_table_pg_maint_unlock(rel.as_ptr()) };
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn mcxt_ref(cx: &HostMemCtx) -> sift_pg_base::pg::McxtRef<'_> {
    cx
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn dml_void(rel: Option<&HostRel>, f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    crate::common::rel_result(rel, f);
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn dml_val<T: Default>(rel: Option<&HostRel>, f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
    crate::common::rel_result_out(rel, T::default(), |out| {
        *out = f()?;
        Ok(())
    })
}
#[cfg(feature = "host-pg")]
pub(crate) fn active_lock_reload(
    rel: &HostRel,
    st: &crate::dml::core_orch::F1TblRel,
) -> Result<(), sift_host::SiftError> {
    use crate::abi::consts::EXCLUSIVE_LOCK;
    use crate::dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;
    let _ = crate::table::f2::pg::lock_page(rel.as_ptr(), SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
    st.reload_dir(rel);
    Ok(())
}
#[cfg(feature = "host-pg")]
pub(crate) fn active_unlock(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    use crate::abi::consts::EXCLUSIVE_LOCK;
    use crate::dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;
    crate::table::f2::pg::unlock_page(rel.as_ptr(), SIFT_ACTIVE_LOCK_BLKNO as u32, EXCLUSIVE_LOCK)?;
    Ok(())
}
#[inline]
pub(crate) fn host_alloc_in(
    context: Option<&HostMemCtx>,
    bytes: usize,
    zero: bool,
) -> Option<&mut [core::mem::MaybeUninit<u8>]> {
    let mut eb = SiftErrBuf::default();
    let req = bytes.max(1);
    let cx = context.map_or(core::ptr::null_mut(), HostMemCtx::as_ptr);
    // SAFETY: the context is borrowed or defaults to the current one.
    unsafe {
        let p = sift_host_alloc(cx, core::ptr::null_mut(), req, 8, zero, &mut eb);
        (!p.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(p.cast(), req))
    }
}
