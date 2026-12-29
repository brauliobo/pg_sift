use crate::f2::preagg::derived_host_plan::shims::sift_bsort_put_raw;
use crate::f2::preagg::derived_plan_api::sched_exec::sift_bsort_next_raw;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::spool::sift_spool_write;
pub use sift_pg_f2_storage::host::{host_try_unit, try_thunk};
pub(crate) unsafe extern "C" fn sift_derived_rec_get_try(
    arg: *mut c_void,
    idx: core::ffi::c_int,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ledger = arg.cast::<crate::preagg::derived::abi::SiftDerivedLedger>();
        if (*ledger).output.is_null() && (*ledger).input.is_null() && !(*ledger).records.is_null() {
            core::ptr::copy_nonoverlapping(
                (*ledger).records.add(idx as usize).cast::<u8>(),
                out,
                core::mem::size_of::<crate::preagg::derived::abi::SiftDerivedRecord>(),
            );
            return SiftStatus::Ok;
        }
        host_try_unit(&mut *err, || {
            let mut tmp = core::mem::MaybeUninit::new(
                <crate::preagg::derived::abi::SiftDerivedRecord as FromZeros>::new_zeroed(),
            )
            .assume_init();
            super::derived_ledger_api::sift_derived_get(arg.cast(), idx, &mut tmp);
            core::ptr::copy_nonoverlapping(
                (&raw const tmp).cast::<u8>(),
                out,
                core::mem::size_of::<crate::preagg::derived::abi::SiftDerivedRecord>(),
            );
        })
    }
}
pub(crate) unsafe extern "C" fn sift_derived_bsort_next_try(
    arg: *mut c_void,
    out: *mut u8,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found = false;
        host_try_unit(&mut *err, || {
            let (mut raw, mut len) = (core::ptr::null(), 0u32);
            if sift_bsort_next_raw(arg.cast(), &mut raw, &mut len) {
                core::ptr::copy_nonoverlapping(raw, out, len as usize);
                *found = true;
            }
        })
    }
}
pub(crate) unsafe extern "C" fn sift_host_derived_dir_spool_put_try(
    arg: *mut c_void,
    raw: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_unit(&mut *err, || {
            sift_spool_write(
                arg.cast(),
                raw.cast(),
                core::mem::size_of::<crate::preagg::derived::abi::SiftDerivedRecord>(),
            );
        })
    }
}
pub(crate) unsafe extern "C" fn sift_host_derived_retire_put_try(
    arg: *mut c_void,
    key: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_unit(&mut *err, || {
            sift_bsort_put_raw(arg.cast(), key, data.cast(), len);
        })
    }
}
