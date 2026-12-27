//! Live Rust FFI implementation replacing `src/col/f2/scope/refresh_parts.c`.

use core::ffi::c_void;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_no_checkpoint_diff: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

use crate::scope::store::ckpt_diff_rt::sift_f2b_hook_checkpoint_diff_free;
use crate::scope::store::v3_rt::sift_f2b_hook_refresh_parts_free;
use crate::scope::store::v3_rt::sift_f2b_hook_v3_plan_diff_free;

pub(crate) use crate::scope::store::v3_rt::sift_f2b_hook_v3_plan_diff_run as sift_rs_f2b_v3_plan_diff;

/// Replaces `sift_f2s_v3_plan_diff_free` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// `plan` must be valid.
pub(crate) unsafe fn sift_f2s_v3_plan_diff_free(plan: *mut c_void) {
    // SAFETY: frees V3 diff plan arrays.
    unsafe { sift_f2b_hook_v3_plan_diff_free(plan.cast()) };
}

pub(crate) use crate::scope::store::v3_rt::sift_f2b_hook_lazy_slot_load_run as sift_rs_f2b_lazy_slot_load;

pub(crate) use crate::scope::store::ckpt_diff_rt::sift_f2b_hook_checkpoint_diff_run as sift_rs_f2b_checkpoint_diff;

/// Replaces `sift_f2s_checkpoint_diff_free` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// `d` must be valid.
pub(crate) unsafe fn sift_f2s_checkpoint_diff_free(d: *mut c_void) {
    // SAFETY: frees checkpoint diff context and live pair map.
    unsafe { sift_f2b_hook_checkpoint_diff_free(d.cast()) };
}

pub(crate) use crate::scope::store::ckpt_diff_rt::sift_f2b_hook_checkpoint_diff_pairs_run as sift_rs_f2b_checkpoint_diff_pairs;

pub(crate) use crate::scope::store::v3_rt::sift_f2b_hook_refresh_parts_run as sift_rs_f2b_refresh_parts;

/// Replaces `sift_f2s_refresh_parts_free` (`src/col/f2/scope/refresh_parts.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2ScopeParts` pointer.
pub(crate) unsafe fn sift_f2s_refresh_parts_free(
    p: *mut crate::scope::store::structs::CScopeParts,
) {
    // SAFETY: deletes owning memory context of `p`.
    unsafe { sift_f2b_hook_refresh_parts_free(p) };
}
