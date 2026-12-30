pub use crate::abi::direct_calls::*;
use crate::abi::par::{CSiftAggParDsmHdr, CSiftAggParShape};
use crate::abi::win_topn::{CSiftSpoolArena, CSiftSpoolRef};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{FileSet, SiftSpool};
pub use sift_pg_core::sys::runtime::spool::{
    sift_spool_arena_size, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_seek,
    sift_spool_write,
};
#[inline]
pub unsafe fn sift_spool_arena_init(ar: *mut CSiftSpoolArena, budget: usize) {
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_arena_init(ar.cast(), budget) };
}
#[inline]
pub unsafe fn sift_spool_shared(
    ar: *mut CSiftSpoolArena,
    fs: *mut FileSet,
    name: *const c_char,
) -> *mut SiftSpool {
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_shared(ar.cast(), fs.cast(), name) }
}
#[inline]
pub unsafe fn sift_spool_open(
    ar: *mut CSiftSpoolArena,
    fs: *mut FileSet,
    name: *const c_char,
    r: CSiftSpoolRef,
) -> *mut SiftSpool {
    let rf = sift_pg_core::sys::runtime::spool::CSiftSpoolRef {
        len: r.len,
        mem: r.mem,
        first: r.first,
    };
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_open(ar.cast(), fs.cast(), name, rf) }
}
#[inline]
pub unsafe fn sift_spool_export(sp: *mut sift_abi::handles::SiftAggSpec) -> CSiftSpoolRef {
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
    fs: *mut FileSet,
    name: *const c_char,
    r: CSiftSpoolRef,
) {
    let rf = sift_pg_core::sys::runtime::spool::CSiftSpoolRef {
        len: r.len,
        mem: r.mem,
        first: r.first,
    };
    unsafe { sift_pg_core::sys::runtime::spool::sift_spool_delete(ar.cast(), fs.cast(), name, rf) };
}
macro_rules! report {
    ($name:ident($($arg:ident: $ty:ty),*) => ($($pass:expr),*)) => {
        #[inline]
        pub unsafe fn $name($($arg: $ty),*) {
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
        raw: *mut u8,
        seg: *mut sift_abi::handles::DsmSegment,
        sh: *const CSiftAggParShape,
        granules: *const u32,
    ) -> *mut CSiftAggParDsmHdr;
    pub fn sift_agg_par_dsm_reinit(hdr: *mut CSiftAggParDsmHdr, granules: *const u32);
    pub fn sift_agg_offset_value_try(
        es: *mut c_void,
        ec: *mut c_void,
        out: *mut i64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}
pub use sift_pg_base::pg::server::sift_rs_own;
