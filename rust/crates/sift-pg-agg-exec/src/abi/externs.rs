//! External C `sift_*` / `group_*` / `agg_*` `extern "C"` declarations.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::HostMemCtx;

pub use crate::abi::direct_calls::*;

use crate::abi::par::{CSiftAggParDsmHdr, CSiftAggParShape};
use crate::abi::win_topn::{CSiftSpoolArena, CSiftSpoolRef};

pub use sift_pg_core::sys::runtime::spool::{
    sift_spool_arena_size, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_seek,
    sift_spool_write,
};

#[inline]
pub unsafe fn sift_spool_arena_init(ar: *mut CSiftSpoolArena, budget: usize) {
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_arena_init`.
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_arena_init(ar.cast(), budget) };
}

#[inline]
pub unsafe fn sift_spool_shared(
    ar: *mut CSiftSpoolArena,
    fs: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_shared`.
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_shared(ar.cast(), fs, name) }
}

#[inline]
pub unsafe fn sift_spool_open(
    ar: *mut CSiftSpoolArena,
    fs: *mut c_void,
    name: *const c_char,
    r: CSiftSpoolRef,
) -> *mut c_void {
    let rf = sift_pg_core::sys::runtime::spool::CSiftSpoolRef {
        len: r.len,
        mem: r.mem,
        first: r.first,
    };
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_open`.
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_open(ar.cast(), fs, name, rf) }
}

#[inline]
pub unsafe fn sift_spool_export(sp: *mut c_void) -> CSiftSpoolRef {
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_export`.
    let rf = unsafe { sift_pg_core::sys::runtime::spool::sift_spool_export(sp) };
    CSiftSpoolRef {
        len: rf.len,
        mem: rf.mem,
        first: rf.first,
    }
}

#[inline]
pub unsafe fn sift_spool_delete(
    ar: *mut CSiftSpoolArena,
    fs: *mut c_void,
    name: *const c_char,
    r: CSiftSpoolRef,
) {
    let rf = sift_pg_core::sys::runtime::spool::CSiftSpoolRef {
        len: r.len,
        mem: r.mem,
        first: r.first,
    };
    // SAFETY: forwarded to `core_runtime::spool_ffi::sift_spool_delete`.
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_delete(ar.cast(), fs, name, rf) };
}

/// The `agg_core::plan` reporting exports take `void *`; these keep the C string types of `agg_plan.h`.
macro_rules! report {
    ($name:ident($($arg:ident: $ty:ty),*) => ($($pass:expr),*)) => {
        #[inline]
        pub unsafe fn $name($($arg: $ty),*) {
            // SAFETY: forwards NUL-terminated C strings the export only reads.
            unsafe { crate::host::$name($($pass),*) };
        }
    };
}

report!(sift_agg_arm_priced(arm: *const c_char, cost: f64, normal: f64) => (arm.cast_mut().cast(), cost, normal));
report!(sift_agg_arm_refused_by(arm: *const c_char, code: u32, why: *const c_char) => (arm.cast_mut().cast(), code, why.cast_mut().cast()));
report!(sift_agg_refuse(arm: *const c_char, code: i32, why: *const c_char, a: f64, b: f64) => (arm.cast_mut().cast(), code as u32, why.cast_mut().cast(), a, b));
report!(sift_agg_arm_used(qlevel: c_int, arm: *const c_char) => (qlevel, arm.cast_mut().cast()));

unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub fn sift_agg_test_checkpoint(r: *const crate::abi::par::CSiftAggParRun, handoff: bool);
    #[cfg(feature = "testing")]
    pub fn sift_agg_test_item_gate();
    #[cfg(feature = "testing")]
    pub fn sift_agg_test_wait();
    pub fn sift_agg_par_dsm_init(
        raw: *mut c_void,
        seg: *mut c_void,
        sh: *const CSiftAggParShape,
        granules: *const u32,
    ) -> *mut CSiftAggParDsmHdr;
    pub fn sift_agg_par_dsm_reinit(hdr: *mut CSiftAggParDsmHdr, granules: *const u32);
    pub fn sift_agg_offset_value(es: *mut c_void, ec: *mut c_void) -> i64;
    pub fn sift_rs_own(
        cx: *mut HostMemCtx,
        p: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
}
