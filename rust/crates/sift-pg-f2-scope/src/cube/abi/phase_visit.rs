//! Unified phase-visit dispatch for `f2a_cube_ffi`.
//!
//! Maps the 23 legacy per-module `sift_f2a_phase_visit_*` callbacks onto
//! `sift_f2a_pg_query(0, ...)` in `src/host_pg/f2_cube_pg_leaf.c`.

use super::{SiftF2aPgArgs, f2a_q};

#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit(id: u32) {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = id;
    // SAFETY: non-throwing phase visit query op 0.
    unsafe { f2a_q(0, &mut a) };
}

#[inline]
pub(crate) unsafe fn sift_f2a_bld_phase_visit(which: u32) {
    if which < 10 {
        // SAFETY: `0 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(0 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_build_time(which: u32) {
    if which < 3 {
        // SAFETY: `10 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(10 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_dirty(which: u32) {
    if which < 7 {
        // SAFETY: `13 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(13 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_dirty_sub(_which: u32) {
    // SAFETY: index 20 is within `f2a_phase_ids`.
    unsafe { sift_f2a_phase_visit(20) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_em(which: u32) {
    if which < 3 {
        // SAFETY: `21 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(21 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_em_read(which: u32) {
    if which < 2 {
        // SAFETY: `24 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(24 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_emit(which: u32) {
    if which < 3 {
        // SAFETY: `26 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(26 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_join(_which: u32) {
    // SAFETY: index 29 is within `f2a_phase_ids`.
    unsafe { sift_f2a_phase_visit(29) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_join_coal(which: u32) {
    if which < 5 {
        // SAFETY: `30 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(30 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_kept_load() {
    // SAFETY: index 35 is within `f2a_phase_ids`.
    unsafe { sift_f2a_phase_visit(35) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_member(which: u32) {
    if which < 6 {
        // SAFETY: `36 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(36 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_merge(which: u32) {
    if which < 7 {
        // SAFETY: `42 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(42 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_merge_par(which: u32) {
    if which < 2 {
        // SAFETY: `49 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(49 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_mpost(which: u32) {
    if which < 9 {
        // SAFETY: `51 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(51 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_mpost_read(which: u32) {
    if which < 9 {
        // SAFETY: `60 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(60 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_pairmap() {
    // SAFETY: index 69 is within `f2a_phase_ids`.
    unsafe { sift_f2a_phase_visit(69) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_pck2(which: u32) {
    if which < 22 {
        // SAFETY: `70 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(70 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_pcontrib(which: u32) {
    if which < 15 {
        // SAFETY: `92 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(92 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_pool(which: u32) {
    if which < 9 {
        // SAFETY: `107 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(107 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_refresh(which: u32) {
    if which < 8 {
        // SAFETY: `116 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(116 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_repair_plan() {
    // SAFETY: index 124 is within `f2a_phase_ids`.
    unsafe { sift_f2a_phase_visit(124) };
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_row_delta(which: u32) {
    if which < 21 {
        // SAFETY: `125 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(125 + which) };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_phase_visit_v3(which: u32) {
    if which < 22 {
        // SAFETY: `146 + which` is within `f2a_phase_ids`.
        unsafe { sift_f2a_phase_visit(146 + which) };
    }
}
