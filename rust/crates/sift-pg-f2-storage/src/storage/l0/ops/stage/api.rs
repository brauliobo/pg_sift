use crate::f2::storage::l0::ops::CStageBy;
use crate::f2::storage::l0::ops::stage::stage_exports::{
    sift_r3_stage_dead, sift_r3_stage_delete, sift_r3_stage_flush, sift_r3_stage_flush_all, sift_r3_stage_get,
    sift_r3_stage_host_staged, sift_r3_stage_rows_among,
};
use crate::manifest::pg_io::pg_call_res;
use core::ffi::c_int;
use core::ptr;
pub extern "C" fn sift_stage_get(
    rel: &sift_abi::HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
) -> *mut sift_pg_table::types::CTxnStage {
    pg_call_res(Some(rel), || Ok(sift_r3_stage_get(rel, spec)?.as_ptr()))
}
pub fn sift_stage_host_staged(st: &mut sift_pg_table::types::CTxnStage, bytes: u64) {
    pg_call_res(None, || sift_r3_stage_host_staged(st, bytes))
}
pub extern "C" fn sift_stage_delete(
    st: &mut sift_pg_table::types::CTxnStage,
    key: &[u8; sift_abi::format::SIFT_BOUND_BYTES],
    tid: u64,
    by: CStageBy,
) {
    pg_call_res(None, || sift_r3_stage_delete(st, key, tid, by))
}
pub fn sift_stage_holds_row(rel: &sift_abi::HostRel, tid: u64) -> bool {
    pg_call_res(Some(rel), || {
        let mut held = false;
        sift_r3_stage_rows_among(rel, &[tid], core::slice::from_mut(&mut held))?;
        Ok(held)
    })
}
pub unsafe extern "C" fn sift_stage_dead(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    n: *mut c_int,
) -> *mut u64 {
    unsafe {
        let rel = &*rel;
        pg_call_res(Some(rel), || {
            let dead = sift_r3_stage_dead(rel, snap.as_ref(), crate::storage::l0::current_mcxt())?;
            *n = dead.len() as c_int;
            Ok(if dead.is_empty() { ptr::null_mut() } else { dead.into_slice()?.into_raw().cast() })
        })
    }
}
pub unsafe extern "C" fn sift_stage_flush(rel: *mut sift_abi::HostRel) {
    unsafe {
        let rel = &*rel;
        pg_call_res(Some(rel), || sift_r3_stage_flush(rel))
    }
}
pub unsafe fn sift_stage_flush_all() {
    pg_call_res(None, sift_r3_stage_flush_all)
}
