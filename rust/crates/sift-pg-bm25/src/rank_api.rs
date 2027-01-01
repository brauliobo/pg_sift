use crate::eval_abi::CSiftPlan;
use crate::host::{alloc_typed, unwrap_or_raise};
use crate::parallel::CSiftPar;
use crate::query_api::checked_call;
use crate::rank::{rank_end, sift_rs_r3_rank_group_floor, sift_rs_r3_rank_tied, sift_rs_r3_rank_ties};
use crate::rank_abi::RankHandle;
use crate::rank_bounds::{rank_begin, rank_parallel};
use crate::rank_search::{
    sift_rs_r3_rank_dead_tid, sift_rs_r3_rank_feedback, sift_rs_r3_rank_max_score, sift_rs_r3_rank_next,
    sift_rs_r3_rank_reopen,
};
use crate::seg_abi::CItemPointerData;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_begin(
    plan: *mut CSiftPlan,
    k: i64,
    verify: Option<
        unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut sift_abi::handles::Varlena) -> bool,
    >,
    arg: *mut c_void,
) -> *mut RankHandle {
    unsafe {
        unwrap_or_raise((|| -> Result<_, SiftError> {
            let rank = rank_begin(plan, k, verify, arg)?;
            let handle = alloc_typed::<RankHandle>((*plan).mcxt.as_ref(), 1, false, false)?;
            handle.write(rank);
            Ok(handle)
        })())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_end(r: *mut RankHandle) {
    unsafe {
        if !(*r).rs.is_null() {
            let rank = *r;
            (*r).rs = ptr::null_mut();
            rank_end(rank);
        }
    }
}
pub unsafe extern "C" fn sift_rank_parallel(r: *mut RankHandle, par: *const CSiftPar) {
    unwrap_or_raise(unsafe { rank_parallel(&mut *(*r).rs, &*par) });
}
pub unsafe extern "C" fn sift_rank_ties(r: *mut RankHandle) {
    unsafe { sift_rs_r3_rank_ties(&mut *(*r).rs) };
}
pub unsafe fn sift_rank_tied(r: &RankHandle) -> bool {
    unsafe { sift_rs_r3_rank_tied(&*r.rs) }
}
pub unsafe fn sift_rank_group_floor(r: &RankHandle, cell: *mut f32) {
    unsafe { sift_rs_r3_rank_group_floor(&mut *r.rs, cell) };
}
pub unsafe fn sift_rank_reopen(r: &RankHandle) {
    unsafe { sift_rs_r3_rank_reopen(&mut *r.rs) };
}
pub unsafe extern "C" fn sift_rank_feedback(r: *mut RankHandle, read: i64, kept: i64, want: i64) {
    unsafe { sift_rs_r3_rank_feedback(&mut *(*r).rs, read, kept, want) };
}
pub unsafe extern "C" fn sift_rank_dead_tid(r: *mut RankHandle, tid: *mut CItemPointerData) {
    unsafe { checked_call(|eb| sift_rs_r3_rank_dead_tid((*r).rs, tid, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_next(r: *mut RankHandle, tid: *mut CItemPointerData, score: *mut f32) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_rank_next((*r).rs, tid, score, &mut ok, eb)) };
    ok
}
pub unsafe fn sift_rank_max_score(r: *mut RankHandle) -> f32 {
    let mut s: f32 = 0.0;
    unsafe { checked_call(|eb| sift_rs_r3_rank_max_score(&mut *(*r).rs, &mut s, eb)) };
    s
}
