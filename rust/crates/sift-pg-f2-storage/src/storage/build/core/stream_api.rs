//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/build/stream_pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::f2::storage::build::core::commit::{
    sift_r3_f2_build_abort_ranged, sift_r3_f2_build_commit_ranged, sift_r3_f2_build_drop,
    sift_r3_f2_build_fuse_decide, sift_r3_f2_build_rel, sift_r3_f2_build_stage_merge,
    sift_r3_f2_build_stage_p1_summary, sift_r3_f2_build_stage_plan_claims,
    sift_r3_f2_build_stage_set_shared_codecs, sift_r3_f2_build_use_range_out,
};
use crate::f2::storage::build::core::stream_finish::sift_r3_part_stream_abort;
use crate::f2::storage::build::core::stream_write::sift_r3_part_stream_push_cursor_row;
use crate::f2::storage::build::core::{CBuildRangeOut, CStageSliceCursor};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_use_range_out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_use_range_out(bs: *mut c_void, out: *mut CBuildRangeOut) {
    // SAFETY: forwards to `sift_r3_f2_build_use_range_out`.
    unsafe { sift_r3_f2_build_use_range_out(bs, out) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_stage_p1_summary`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_p1_summary(bs: *const c_void) -> *mut c_void {
    // SAFETY: forwards to `sift_r3_f2_build_stage_p1_summary`.
    unsafe { sift_r3_f2_build_stage_p1_summary(bs) }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_stage_set_shared_codecs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_set_shared_codecs(bs: *mut c_void, sc: *mut c_void) {
    // SAFETY: forwards to `sift_r3_f2_build_stage_set_shared_codecs`.
    unsafe { sift_r3_f2_build_stage_set_shared_codecs(bs, sc) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_stage_plan_claims`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_plan_claims(bs: *const c_void, claims: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_build_stage_plan_claims(bs, claims, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_stage_merge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_merge(bs: *mut c_void, claims: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_build_stage_merge(bs, claims, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_rel(bs: *const c_void) -> *const c_void {
    // SAFETY: forwards to `sift_r3_f2_build_rel`.
    unsafe { sift_r3_f2_build_rel(bs) }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_fuse_decide`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_fuse_decide(
    bs: *mut c_void,
    sc: *const c_void,
    nparticipants: c_int,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_r3_f2_build_fuse_decide(bs, sc, nparticipants, out, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_drop`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_drop(bs: *mut c_void, unwind: bool) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_f2_build_drop(bs, unwind, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_abort_ranged`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_abort_ranged(bs: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_f2_build_abort_ranged(bs, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_build_commit_ranged`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_commit_ranged(bs: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |any, eb| {
            sift_r3_f2_build_commit_ranged(bs, any, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_stream_push_cursor_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_stream_push_cursor_row(
    w: *mut c_void,
    cur: *mut CStageSliceCursor,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_part_stream_push_cursor_row(w, cur, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_stream_abort`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_stream_abort(w: *mut c_void) {
    // SAFETY: forwards to `sift_r3_part_stream_abort`.
    unsafe { sift_r3_part_stream_abort(w) };
}
