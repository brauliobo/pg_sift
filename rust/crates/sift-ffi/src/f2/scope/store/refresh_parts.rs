//! Live Rust FFI implementation replacing `src/col/f2/scope/refresh_parts.c`.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::refresh_budget::CSiftF2PartDiff;
use crate::ffi_guard;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_no_checkpoint_diff: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

use super::ckpt_diff_rt::{
    sift_f2b_hook_checkpoint_diff_free, sift_f2b_hook_checkpoint_diff_pairs_run,
    sift_f2b_hook_checkpoint_diff_run,
};
use super::v3_rt::{
    sift_f2b_hook_lazy_slot_load_run, sift_f2b_hook_refresh_parts_free,
    sift_f2b_hook_refresh_parts_run, sift_f2b_hook_v3_plan_diff_free,
    sift_f2b_hook_v3_plan_diff_run,
};

/// Replaces `sift_f2s_v3_plan_diff` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_v3_plan_diff(
    old: *const c_void,
    mr: *const c_void,
    allow_skip: bool,
    plan: *mut c_void,
    d: *mut CSiftF2PartDiff,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: plans partition-scoped V3 diff inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_v3_plan_diff_run(old, mr, allow_skip, plan, d, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_v3_plan_diff_free` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// `plan` must be valid.
pub(crate) unsafe fn sift_f2s_v3_plan_diff_free(plan: *mut c_void) {
    // SAFETY: frees V3 diff plan arrays.
    unsafe { sift_f2b_hook_v3_plan_diff_free(plan) };
}

/// Replaces `sift_f2s_lazy_slot_load` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_lazy_slot_load(
    p: *mut c_void,
    gidx: u32,
    g: *mut u32,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: loads untouched V3 partition on demand inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_lazy_slot_load_run(p, gidx, g, slot_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_checkpoint_diff` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_checkpoint_diff(
    heap: *mut c_void,
    owner: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    old: *const c_void,
    write: bool,
    limit: u32,
    out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: diffs old pair checkpoint against live pair map inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_checkpoint_diff_run(
                    heap, owner, cfg, snap, old, write, limit, out, ok_out, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_checkpoint_diff_free` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// `d` must be valid.
pub(crate) unsafe fn sift_f2s_checkpoint_diff_free(d: *mut c_void) {
    // SAFETY: frees checkpoint diff context and live pair map.
    unsafe { sift_f2b_hook_checkpoint_diff_free(d) };
}

/// Replaces `sift_f2s_checkpoint_diff_pairs` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// All pointers must be valid (`fallback_reason_out` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_checkpoint_diff_pairs(
    storage: *const c_void,
    heap: *mut c_void,
    store: *mut c_void,
    cfg: *mut c_void,
    snap: *mut c_void,
    old: *const c_void,
    rb: *const c_void,
    live_rows: u64,
    rebuild_steps: u64,
    changed: *mut c_void,
    edits_out: *mut *mut c_void,
    ranged: *mut bool,
    fallback_reason_out: *mut *const core::ffi::c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: computes changed member edits or triggers reconcile_cost fallback.
            unsafe {
                sift_f2b_hook_checkpoint_diff_pairs_run(
                    storage,
                    heap,
                    store,
                    cfg,
                    snap,
                    old,
                    rb,
                    live_rows,
                    rebuild_steps,
                    changed,
                    edits_out,
                    ranged,
                    fallback_reason_out,
                    ok_out,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_refresh_parts` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// All pointers must be valid (`diff` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_refresh_parts(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    pm: *mut c_void,
    mr: *const c_void,
    old: *const c_void,
    diff: *const CSiftF2PartDiff,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: constructs `SiftF2ScopeParts` in its own context inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_refresh_parts_run(
                    heap, rel, store, cfg, snap, pm, mr, old, diff, out_ptr, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_refresh_parts_free` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2ScopeParts` pointer.
pub(crate) unsafe fn sift_f2s_refresh_parts_free(p: *mut c_void) {
    // SAFETY: deletes owning memory context of `p`.
    unsafe { sift_f2b_hook_refresh_parts_free(p) };
}
