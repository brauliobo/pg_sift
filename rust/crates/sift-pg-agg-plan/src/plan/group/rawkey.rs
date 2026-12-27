use crate::plan::common::{c_slice, req_mut};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::hash::hash_bytes;
pub use sift_pg_agg_exec::shared::plan::group_rawkey::SiftRsRawKeys;
use sift_plan_ir::rawkey::RawKeysCore;
pub extern "C" fn sift_rs_rawkeys_new() -> *mut SiftRsRawKeys {
    Box::into_raw(Box::new(SiftRsRawKeys(RawKeysCore::new())))
}
pub unsafe extern "C" fn sift_rs_rawkeys_drop(m: *mut c_void) {
    if !m.is_null() {
        unsafe { drop(Box::from_raw(m.cast::<SiftRsRawKeys>())) };
    }
}
pub unsafe extern "C" fn sift_rs_rawkeys_presize(m: *mut SiftRsRawKeys, n: u32) {
    if let Some(rk) = unsafe { m.as_mut() } {
        rk.0.presize(n);
    }
}
pub unsafe extern "C" fn sift_rs_rawkeys_code(
    m: *mut SiftRsRawKeys,
    p: *const c_void,
    len: u32,
    out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let (rk, out_slot, key) = (
                    req_mut(m, "sift_rs_rawkeys_code")?,
                    req_mut(out, "sift_rs_rawkeys_code: out")?,
                    c_slice(p.cast::<u8>(), len as usize),
                );
                let slot = rk.0.code_mut(key, hash_bytes).map_err(|_| {
                    SiftError::limit(
                        "an aggregate key column has more distinct values than one interner holds",
                        "Group by fewer keys, or run the statement with sift.enable_agg = off.",
                    )
                })?;
                *out_slot = core::ptr::from_mut(slot);
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_rawkeys_bytes(m: *const SiftRsRawKeys) -> u64 {
    unsafe { m.as_ref() }.map_or(0, |rk| rk.0.memory_bytes())
}
pub unsafe extern "C" fn sift_rs_rawkeys_reset(m: *mut SiftRsRawKeys) {
    if let Some(rk) = unsafe { m.as_mut() } {
        rk.0.reset();
    }
}
