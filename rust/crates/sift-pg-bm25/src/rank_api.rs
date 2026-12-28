use crate::eval_abi::CSiftPlan;
use crate::host::pg_alloc;
use crate::query_api::{check_r3, checked_call};
use crate::rank::{
    sift_rs_r3_rank_drop, sift_rs_r3_rank_end, sift_rs_r3_rank_group_floor, sift_rs_r3_rank_tied,
    sift_rs_r3_rank_ties,
};
use crate::rank_abi::Ranker;
use crate::rank_bounds::{sift_rs_r3_rank_begin, sift_rs_r3_rank_parallel};
use crate::rank_search::{
    sift_rs_r3_rank_dead_tid, sift_rs_r3_rank_feedback, sift_rs_r3_rank_max_score,
    sift_rs_r3_rank_next, sift_rs_r3_rank_reopen,
};
use crate::seg_abi::CItemPointerData;
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftPar;
use sift_abi::{SiftErrBuf, SiftStatus};
#[repr(C)]
#[derive(Debug)]
pub struct RankHandle {
    pub rs: *mut Ranker,
    pub drop_handle: *mut c_void,
}
use crate::dispatch::{rs_disarm_drop_handle, rs_register_drop_handle};
unsafe extern "C" fn rank_drop_void(p: *mut c_void) {
    unsafe { sift_rs_r3_rank_drop(p.cast::<Ranker>()) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_begin(
    plan: *mut CSiftPlan,
    k: i64,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut CItemPointerData,
            bool,
            *mut *mut sift_abi::handles::Varlena,
        ) -> bool,
    >,
    arg: *mut c_void,
) -> *mut RankHandle {
    unsafe {
        let mut rs = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_r3_rank_begin(plan, k, verify, arg, &mut rs, &mut eb);
        check_r3(st, &eb);
        let mut raw = ptr::null_mut();
        let st2 = pg_alloc(
            (*plan).mcxt,
            core::mem::size_of::<RankHandle>(),
            true,
            false,
            &mut raw,
            &mut eb,
        );
        if st2 != SiftStatus::Ok {
            sift_rs_r3_rank_drop(rs);
            check_r3(st2, &eb);
        }
        let h = raw.cast::<RankHandle>();
        (*h).rs = rs;
        (*h).drop_handle = rs_register_drop_handle((*plan).mcxt, rs.cast(), rank_drop_void);
        h
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_end(r: *mut RankHandle) {
    unsafe {
        if !(*r).rs.is_null() {
            let p = (*r).rs;
            (*r).rs = ptr::null_mut();
            rs_disarm_drop_handle((*r).drop_handle);
            sift_rs_r3_rank_end(p);
        }
    }
}
pub unsafe extern "C" fn sift_rank_parallel(r: *mut RankHandle, par: *mut SiftPar) {
    unsafe { checked_call(|eb| sift_rs_r3_rank_parallel((*r).rs, par.cast(), eb)) };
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
pub unsafe extern "C" fn sift_rank_next(
    r: *mut RankHandle,
    tid: *mut CItemPointerData,
    score: *mut f32,
) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_rank_next((*r).rs, tid, score, &mut ok, eb)) };
    ok
}
pub unsafe fn sift_rank_max_score(r: *mut RankHandle) -> f32 {
    let mut s: f32 = 0.0;
    unsafe { checked_call(|eb| sift_rs_r3_rank_max_score(&mut *(*r).rs, &mut s, eb)) };
    s
}
