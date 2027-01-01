use super::rel_handle;
use crate::c::{CAbiHost, sift_host_alloc};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::MetaPage;
use sift_f2_manifest::scopedir::scope_dir_has_blocks_from;
use sift_host::{BlockNo, SiftError};
pub(crate) fn host_alloc_copy<T: Copy>(items: &[T]) -> Result<*mut T, SiftError> {
    unsafe {
        if items.is_empty() {
            return Ok(ptr::null_mut());
        }
        let bytes = core::mem::size_of_val(items);
        let align = core::mem::align_of::<T>();
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, align, false, &mut eb);
        if raw.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            let st = if st.is_ok() { SiftStatus::ErrOom } else { st };
            return Err(sift_pg_base::guard::err_from_buf(st, &eb));
        }
        let dst = raw.cast::<T>();
        sift_pg_base::guard::write_slice(dst, items.as_ref());
        Ok(dst)
    }
}
pub unsafe fn sift_rs_scopedir_from(rel: &HostRel, lo: u32, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let _f = || {
            let rel_h = rel_handle(rel);
            let meta = MetaPage::read(&CAbiHost, rel_h, None, false)?;
            let has_high = scope_dir_has_blocks_from(&CAbiHost, rel_h, &meta.data, BlockNo::new(lo))?;
            *out = has_high;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
