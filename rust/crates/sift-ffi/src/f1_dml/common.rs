//! Shared allocation helpers, C-ABI constants, and externs for `f1_dml`.

#[cfg(feature = "host-pg")]
use core::ffi::c_int;
use core::ffi::c_void;

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::c_host::sift_host_alloc;

#[cfg(feature = "host-pg")]
pub(crate) const OVF_PAYLOAD: u32 =
    (crate::abi::consts::SIFT_PAGE_PAYLOAD as u32) - crate::abi::consts::TBL_PAGE_INIT;
#[cfg(feature = "host-pg")]
pub(crate) const REL_TGT_BLK: usize = 448;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) static sift_col_format_minor: c_int;
}

/// Acquires the active-segment exclusive lock and reloads the F1 directory into `st`,
/// returning the updated directory pointer.
#[cfg(feature = "host-pg")]
pub(crate) fn active_lock_reload_dir(
    rel: *mut c_void,
    st: *mut c_void,
) -> Result<*const c_void, sift_host::SiftError> {
    use crate::abi::consts::EXCLUSIVE_LOCK;
    use crate::f1_dml::c_prims::{f1_xact, ptr_at, rd_at, rel_off};
    use crate::f1_dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;
    use crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_dir_reload;

    let _ = f1_xact(
        0,
        &[rel],
        &[SIFT_ACTIVE_LOCK_BLKNO],
        i64::from(EXCLUSIVE_LOCK),
    )?;
    // SAFETY: `st` is a valid `SiftTblRel` whose `cxt` and `dir` fields are readable/writable.
    unsafe {
        let st_cxt: *mut c_void = rd_at(st, rel_off::CXT);
        let dir_slot = ptr_at(st, rel_off::DIR);
        sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast());
        Ok(rd_at(st, rel_off::DIR))
    }
}

/// Releases the active-segment exclusive lock on `rel`.
#[cfg(feature = "host-pg")]
pub(crate) fn active_unlock(rel: *mut c_void) -> Result<(), sift_host::SiftError> {
    use crate::abi::consts::EXCLUSIVE_LOCK;
    use crate::f1_dml::c_prims::f1_xact;
    use crate::f1_dml::load_ring::SIFT_ACTIVE_LOCK_BLKNO;

    let _ = f1_xact(
        1,
        &[rel],
        &[SIFT_ACTIVE_LOCK_BLKNO],
        i64::from(EXCLUSIVE_LOCK),
    )?;
    Ok(())
}

/// Allocates `bytes` (at least 1 byte) in host memory context `cx` (or current context when null)
/// without ever `longjmp`ing across Rust frames.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext` pointer.
#[inline]
pub(crate) unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    let req = bytes.max(1);
    // SAFETY: `sift_host_alloc` wraps PostgreSQL allocation in `SIFT_HOST_TRY` and never longjmps.
    unsafe { sift_host_alloc(cx, core::ptr::null_mut(), req, 8, zero, &mut eb) }
}
