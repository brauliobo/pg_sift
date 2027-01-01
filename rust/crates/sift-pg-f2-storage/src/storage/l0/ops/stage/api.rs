use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::l0::ops::CStageBy;
use crate::f2::storage::l0::ops::stage::stage_exports::{
    sift_r3_stage_dead, sift_r3_stage_delete, sift_r3_stage_flush, sift_r3_stage_flush_all, sift_r3_stage_get,
    sift_r3_stage_host_staged, sift_r3_stage_rows_among,
};
use core::ffi::c_int;
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
pub unsafe extern "C" fn sift_stage_get(
    rel: *mut sift_abi::HostRel,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
) -> *mut sift_pg_table::types::CTxnStage {
    unsafe { pg_rs_call_out(rel, ptr::null_mut(), |st, eb| sift_r3_stage_get(&*rel, spec.cast(), st, eb)) }
}
pub unsafe fn sift_stage_host_staged(st: *mut sift_pg_table::types::CTxnStage, bytes: u64) {
    unsafe { pg_global::result(|| sift_r3_stage_host_staged(st, bytes)) };
}
pub unsafe extern "C" fn sift_stage_delete(
    st: *mut sift_pg_table::types::CTxnStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
) {
    unsafe {
        pg_global::call(|eb| sift_r3_stage_delete(st, key, tid, by, eb));
    }
}
pub unsafe fn sift_stage_holds_row(rel: &sift_abi::HostRel, tid: u64) -> bool {
    unsafe {
        pg_result_out(rel.as_ptr(), false, |held| sift_r3_stage_rows_among(rel, &[tid], core::slice::from_mut(held)))
    }
}
pub unsafe extern "C" fn sift_stage_dead(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    n: *mut c_int,
) -> *mut u64 {
    unsafe { pg_result_out(rel, ptr::null_mut(), |d| sift_r3_stage_dead(&*rel, snap, n, d)) }
}
pub unsafe extern "C" fn sift_stage_flush(rel: *mut sift_abi::HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(rel, || sift_r3_stage_flush(&*rel)) };
}
pub unsafe fn sift_stage_flush_all() {
    unsafe { pg_global::result(|| sift_r3_stage_flush_all()) };
}
