//! Direct C-ABI entrypoints for `SiftRanker` (replaces public trampolines of
//! `src/bm25/bridge/rank_host.c`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
use crate::r3_bm25_ffi::eval_abi::CSiftPlan;
use crate::r3_bm25_ffi::host::r3_host_alloc;
use crate::r3_bm25_ffi::rank_abi::Ranker;
use crate::r3_bm25_ffi::rank_bounds::{sift_rs_r3_rank_begin, sift_rs_r3_rank_parallel};
use crate::r3_bm25_ffi::rank_core::{
    sift_rs_r3_rank_drop, sift_rs_r3_rank_end, sift_rs_r3_rank_group_floor, sift_rs_r3_rank_tied,
    sift_rs_r3_rank_ties,
};
use crate::r3_bm25_ffi::rank_search::{
    sift_rs_r3_rank_dead_tid, sift_rs_r3_rank_feedback, sift_rs_r3_rank_max_score,
    sift_rs_r3_rank_next, sift_rs_r3_rank_reopen,
};
use crate::r3_bm25_ffi::seg_abi::CItemPointerData;

/// Opaque `SiftRanker` handle registered on `plan->mcxt`.
#[repr(C)]
#[derive(Debug)]
pub struct R3RankHandle {
    pub rs: *mut Ranker,
    pub drop_handle: *mut c_void,
}

use crate::r3_bm25_ffi::host_ops::{rs_disarm_drop_handle, rs_register_drop_handle};

unsafe extern "C" fn rank_drop_void(p: *mut c_void) {
    // SAFETY: `p` was created by `sift_rs_r3_rank_begin`.
    unsafe { sift_rs_r3_rank_drop(p.cast::<Ranker>()) };
}

/// Begins a BM25 top-k ranker (`sift_rank_begin`).
///
/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_begin(
    plan: *mut CSiftPlan,
    k: i64,
    verify: Option<
        unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut c_void) -> bool,
    >,
    arg: *mut c_void,
) -> *mut R3RankHandle {
    let mut rs: *mut Ranker = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: constructs `Ranker` in Rust.
    let st = unsafe { sift_rs_r3_rank_begin(plan, k, verify, arg, &mut rs, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: allocates handle in `plan->mcxt` and registers drop callback.
    let st2 = unsafe {
        r3_host_alloc(
            (*plan).mcxt,
            core::mem::size_of::<R3RankHandle>(),
            true,
            false,
            &mut raw,
            &mut eb,
        )
    };
    if st2 != SiftStatus::Ok {
        // SAFETY: drops `rs` before raising.
        unsafe {
            sift_rs_r3_rank_drop(rs);
            check_r3(st2, &eb);
        }
    }
    let h = raw.cast::<R3RankHandle>();
    // SAFETY: `h` is freshly allocated.
    unsafe {
        (*h).rs = rs;
        (*h).drop_handle = rs_register_drop_handle((*plan).mcxt, rs.cast(), rank_drop_void);
    }
    h
}

/// Ends and frees a BM25 ranker (`sift_rank_end`).
///
/// # Safety
/// `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_end(r: *mut R3RankHandle) {
    // SAFETY: drops Rust ranker via `sift_rs_r3_rank_end` and disarms MCXT callback.
    unsafe {
        if !(*r).rs.is_null() {
            let p = (*r).rs;
            (*r).rs = ptr::null_mut();
            rs_disarm_drop_handle((*r).drop_handle);
            sift_rs_r3_rank_end(p);
        }
    }
}

/// Attaches parallel state `par` to `r` (`sift_rank_parallel`).
///
/// # Safety
/// `r` and `par` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_parallel(r: *mut R3RankHandle, par: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust ranker.
    let st = unsafe { sift_rs_r3_rank_parallel((*r).rs, par, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_ties(r: *mut R3RankHandle) {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_r3_rank_ties((*r).rs) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_tied(r: *const R3RankHandle) -> bool {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_r3_rank_tied((*r).rs) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_group_floor(r: *mut R3RankHandle, cell: *mut f32) {
    // SAFETY: `r` and `cell` are valid.
    unsafe { sift_rs_r3_rank_group_floor((*r).rs, cell) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_reopen(r: *mut R3RankHandle) {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_r3_rank_reopen((*r).rs) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_feedback(r: *mut R3RankHandle, read: i64, kept: i64, want: i64) {
    // SAFETY: `r` is valid.
    unsafe { sift_rs_r3_rank_feedback((*r).rs, read, kept, want) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_dead_tid(r: *mut R3RankHandle, tid: *mut CItemPointerData) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust ranker.
    let st = unsafe { sift_rs_r3_rank_dead_tid((*r).rs, tid, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_next(
    r: *mut R3RankHandle,
    tid: *mut CItemPointerData,
    score: *mut f32,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust ranker.
    let st = unsafe { sift_rs_r3_rank_next((*r).rs, tid, score, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rank_max_score(r: *mut R3RankHandle) -> f32 {
    let mut s: f32 = 0.0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust ranker.
    let st = unsafe { sift_rs_r3_rank_max_score((*r).rs, &mut s, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    s
}
