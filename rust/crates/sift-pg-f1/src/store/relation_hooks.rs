use crate::store::host::InspectRuntime;
use crate::store::shims::prelude::*;
use crate::store::shims::sift_f1c_rel_nblocks_try;
use sift_pg_base::pg_leaf;
pub(crate) unsafe fn sift_f1s_free_stats_try(
    rel: *mut sift_abi::HostRel,
    out: *mut CFreeStats,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut fs = CFreeStats::default();
    let st = store_free_stats_rs(rel, &mut fs, err);
    if st.is_ok() {
        unsafe { *out = fs };
    }
    st
}
pub(crate) unsafe fn sift_f1s_free_below_try(
    rel: *mut sift_abi::HostRel,
    limit: u32,
    min_run: u32,
    out: *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = store_free_below_rs(rel, limit, min_run)?;
            Ok(())
        })
    }
}
pub(crate) unsafe fn sift_f1s_free_profile_try(
    rel: *mut sift_abi::HostRel,
    min_run: u32,
    fp_out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *fp_out = store_free_profile_rs(rel, min_run)?;
            Ok(())
        })
    }
}
pub(crate) fn sift_f1s_rel_is_index(rel: *mut sift_abi::HostRel) -> bool {
    rel_info(rel).is_index
}
pub(crate) fn sift_f1s_rel_file_is_new(rel: *mut sift_abi::HostRel) -> bool {
    rel_info(rel).file_is_new
}
pub(crate) use crate::store::shims::prelude::f1s_online_fallback_possible as sift_f1s_online_fallback_possible;
pub(crate) fn sift_f1s_standby_streams() -> bool {
    unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
}
pub(crate) use crate::store::shims::prelude::cut_say_skipped_rs as sift_f1s_say_skipped;
pub(crate) fn sift_f1s_skip_level(elevel: i32) -> i32 {
    let mut a = pg_leaf!(InspectRuntime; n0: 5, i0: i64::from(elevel));
    unsafe { a.read() };
    a.i0 as i32
}
pub(crate) use crate::store::shims::prelude::{
    f1s_cut_lock_rs as sift_f1s_cut_lock_try, f1s_lock_for_cut_rs as sift_f1s_lock_for_cut_try,
    f1s_note_shrink_rs as sift_f1s_note_shrink_try,
};
pub(crate) fn sift_f1s_unlock_rel(rel: *mut sift_abi::HostRel, mode: i32) {
    unsafe { UnlockRelation(rel, mode) };
}
pub(crate) use crate::store::shims::prelude::{
    sift_rs_f1_store_tail_blocks as sift_f1s_store_tail_blocks_try,
    sift_rs_f1_store_truncate as sift_f1s_store_truncate_try,
};
pub(crate) unsafe fn sift_f1s_recycle_try(
    rel: *mut sift_abi::HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = 0;
    unsafe { crate::guard::run_ffi(err, || sift_rs_f1_recycle(rel, &mut r)) }
}
pub(crate) fn sift_f1s_space_test_point(phase: i32) {
    let mut a = pg_leaf!(InspectRuntime; n0: 6, i0: i64::from(phase));
    unsafe { a.read() };
}
pub(crate) use crate::store::shims::prelude::{
    f1i_verify_run_rs as sift_f1i_verify_run_try, f1s_orphan_sweep_rs as sift_f1s_orphan_sweep_try,
    f1s_run_chain_step_rs as sift_f1s_run_chain_step_try,
    f1s_run_move_step_rs as sift_f1s_run_move_step_try,
    f1s_run_shift_step_rs as sift_f1s_run_shift_step_try,
    f1s_run_shrink_step_rs as sift_f1s_run_shrink_step_try,
    f1s_test_space_error_rs as sift_f1s_test_space_error_try,
};
/* ---- Lane & Tomb (`sift_f1lt_*`, `sift_f1tw_*`) ---- */
pub(crate) use crate::store::shims::prelude::page_set_used as sift_f1lt_set_page_used;
pub(crate) unsafe fn sift_f1lt_rel_nblocks_try(
    index: *mut sift_abi::HostRel,
    n_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *n_out = sift_f1c_rel_nblocks_try(index)?;
            Ok(())
        })
    }
}
pub(crate) use crate::store::shims::prelude::check_interrupts as sift_f1lt_check_interrupts_try;
pub(crate) use crate::store::shims::prelude::f1lt_lane_blocks_rs as sift_f1lt_lane_blocks_try;
