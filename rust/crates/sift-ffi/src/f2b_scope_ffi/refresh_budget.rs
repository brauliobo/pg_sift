//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/refresh_diff.c`
//! - `src/col/f2/scope/budget.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::MAX_ALLOC_SIZE;
use super::spill_handoff::CSiftScopePoolBudget;
use crate::ffi_guard;

use sift_abi::pg::BLCKSZ;
const SIFT_MEM_SOFT_PCT: u64 = 80;
const SIFT_SCOPE_DUE_MAX_ROWS: u64 = 2_000_000;
const SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS: u32 = 2048;
const SIFT_SCOPE_DUE_PAIR_EDITS: u32 = 1024;
const SIFT_SCOPE_FRESH: i32 = 0;
const SIFT_SCOPE_DUE: i32 = 1;
const SIFT_SCOPE_URGENT: i32 = 2;

/// Exact C ABI layout of `SiftScopeNewPart` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeNewPart {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad0: u32,
    pub part_id: u64,
    pub phys_first: u32,
    pub pad1: u32,
}

/// Exact C ABI layout of `SiftF2PartDiff` (112 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PartDiff {
    pub retired: *mut u64,
    pub nretired: u32,
    pub nbridged: u32,
    pub added: *mut CSiftScopeNewPart,
    pub added_bytes: *mut u64,
    pub nadded: u32,
    pub min_added: u32,
    pub nkept: u32,
    pub pad0: u32,
    pub added_rows: u64,
    pub bridged_rows: u64,
    pub kept_rows: u64,
    pub unmerged_rows: u64,
    pub absorbable_rows: u64,
    pub absorbing: *mut u64,
    pub nabsorbing: u32,
    pub delta_partitions: u32,
    pub partial: bool,
    pub no_v3_skip: bool,
    pub pad1: [u8; 6],
}

/// Exact C ABI layout of `SiftScopeRefreshBudget` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeRefreshBudget {
    pub root_cx: *mut HostMemCtx,
    pub total_budget: u64,
    pub resident_bytes: u64,
    pub remaining_bytes: u64,
    pub pool_limit: u64,
    pub pool_budget: CSiftScopePoolBudget,
}

const _: () = assert!(size_of::<CSiftScopeNewPart>() == 32);
const _: () = assert!(size_of::<CSiftF2PartDiff>() == 112);
const _: () = assert!(size_of::<CSiftScopeRefreshBudget>() == 72);

use super::cow_root_ffi::sift_f2s_obj_limit;

use super::over_rt::sift_f2s_overlay_rows;
use super::pg_leaf::sift_pg_mcxt_allocated as sift_f2b_hook_mcxt_allocated;
use super::refresh_rt::{
    sift_f2b_hook_budget_attach, sift_f2b_hook_budget_bind_spec,
    sift_f2b_hook_budget_limit_or_members, sift_f2b_hook_budget_log_slice,
    sift_f2b_hook_budget_member_cap_env, sift_f2b_hook_budget_pair_cap_base,
    sift_f2b_hook_diff_parts_run, sift_f2b_hook_input_slice_budget_run,
    sift_f2b_hook_part_shape_run, sift_f2b_hook_request_refresh_run, sift_f2b_hook_temp_file_limit,
};

/* ---- 1. refresh_diff.c ---- */

#[inline]
fn scope_refresh_tier(
    retired: u32,
    bridged: u32,
    pair_edits: u32,
    added: u64,
    kept: u64,
    overlay_rows: u64,
) -> i32 {
    if retired > bridged
        || pair_edits > SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
        || (added > 0 && added >= (overlay_rows.saturating_mul(4).saturating_add(4)) / 5)
    {
        return SIFT_SCOPE_URGENT;
    }
    if pair_edits >= SIFT_SCOPE_DUE_PAIR_EDITS
        || retired > 1
        || (added > 0
            && added
                >= SIFT_SCOPE_DUE_MAX_ROWS
                    .min((kept.saturating_add(added).saturating_add(49)) / 50))
    {
        return SIFT_SCOPE_DUE;
    }
    SIFT_SCOPE_FRESH
}

/// Replaces `sift_f2s_due` (`src/col/f2/scope/refresh_diff.c`).
///
/// # Safety
/// `d` must be a valid `SiftF2PartDiff` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_due(d: *const CSiftF2PartDiff, changed_pairs: u32) -> i32 {
    // SAFETY: `d` is valid.
    let diff = unsafe { &*d };
    let covered = diff.kept_rows.wrapping_add(diff.bridged_rows);
    let added = diff
        .added_rows
        .wrapping_sub(diff.bridged_rows)
        .wrapping_add(if diff.nretired > 0 {
            diff.unmerged_rows
        } else {
            0
        });
    let edits = (u64::from(changed_pairs).saturating_add(diff.absorbable_rows))
        .min(u64::from(u32::MAX)) as u32;
    // SAFETY: pure math helper.
    let ov = sift_f2s_overlay_rows(covered);
    scope_refresh_tier(diff.nretired, diff.nbridged, edits, added, covered, ov)
}

/// Replaces `sift_f2s_diff_unchanged` (`src/col/f2/scope/refresh_diff.c`).
///
/// # Safety
/// `d` must be a valid `SiftF2PartDiff` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_diff_unchanged(
    d: *const CSiftF2PartDiff,
    changed_pairs: u32,
) -> bool {
    // SAFETY: `d` is valid.
    let diff = unsafe { &*d };
    diff.nretired == 0
        && diff.nadded == 0
        && changed_pairs == 0
        && diff.absorbable_rows == 0
        && diff.delta_partitions == 0
}

/// Replaces `sift_f2s_part_shape` (`src/col/f2/scope/refresh_diff.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_part_shape(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    ngranules: *mut u32,
    nrows: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads part shape (opens part in scratch context if `ngranules == 0 && nrows > 0`).
            unsafe { sift_f2b_hook_part_shape_run(rel, d, part_id, ngranules, nrows, eb) }
        })
    })
}

/// Replaces `sift_f2s_diff_parts_with_mode` (`src/col/f2/scope/refresh_diff.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_diff_parts_with_mode(
    rel: *mut c_void,
    old: *const c_void,
    mr: *const c_void,
    allow_v3_skip: bool,
    d: *mut CSiftF2PartDiff,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: computes part diff against `old` and `mr`.
            unsafe { sift_f2b_hook_diff_parts_run(rel, old, mr, allow_v3_skip, d, eb) }
        })
    })
}

/* ---- 2. budget.c ---- */

/// Replaces `sift_f2s_refresh_budget_prepare` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` and `root_cx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_budget_prepare(
    rb: *mut CSiftScopeRefreshBudget,
    root_cx: *mut HostMemCtx,
    total_budget: u64,
) {
    // SAFETY: reads `temp_file_limit` and `MemoryContextMemAllocated`.
    let (tfl, resident, obj_cap) = unsafe {
        (
            sift_f2b_hook_temp_file_limit(),
            sift_f2b_hook_mcxt_allocated(root_cx as *mut c_void),
            sift_f2s_obj_limit(),
        )
    };
    let soft_total = if tfl == 0 {
        total_budget
    } else {
        (total_budget.saturating_mul(SIFT_MEM_SOFT_PCT)) / 100
    };
    let remaining = total_budget.saturating_sub(resident);
    let min_work = total_budget.min((total_budget / 8).max((BLCKSZ as u64) * 16));
    let work = remaining.max(min_work);
    let share = if tfl == 0 {
        work
    } else {
        (work / 8).max((BLCKSZ as u64) * 2)
    };
    // SAFETY: writes initialized budget struct.
    unsafe {
        *rb = CSiftScopeRefreshBudget {
            root_cx,
            total_budget,
            resident_bytes: resident,
            remaining_bytes: remaining,
            pool_limit: obj_cap.min(share),
            pool_budget: CSiftScopePoolBudget {
                limit: soft_total,
                used: 0,
                peak: 0,
                live_cx: root_cx as *mut c_void,
            },
        };
    }
}

/// Replaces `sift_f2s_refresh_budget_bind` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` and `spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_budget_bind(
    rb: *mut CSiftScopeRefreshBudget,
    spec: *mut c_void,
) {
    // SAFETY: `rb` is valid.
    let b = unsafe { &mut *rb };
    let total_budget = b.total_budget;
    // SAFETY: reads PG memory stats and limits.
    let (tfl, cx_live, obj_cap) = unsafe {
        (
            sift_f2b_hook_temp_file_limit(),
            sift_f2b_hook_mcxt_allocated(b.root_cx as *mut c_void),
            sift_f2s_obj_limit(),
        )
    };
    let resident = b.pool_budget.used.max(cx_live);
    let remaining = total_budget.saturating_sub(resident);
    let min_work = total_budget.min((total_budget / 8).max((BLCKSZ as u64) * 16));
    let work = remaining.max(min_work);
    let share = if tfl == 0 {
        work
    } else {
        (work / 8).max((BLCKSZ as u64) * 2)
    };
    b.resident_bytes = resident;
    b.remaining_bytes = remaining;
    b.pool_limit = obj_cap.min(share);
    // SAFETY: binds computed fields onto `SiftScopeBuildSpec`.
    unsafe {
        sift_f2b_hook_budget_bind_spec(
            spec,
            work,
            &raw mut b.pool_budget,
            b.pool_limit,
            total_budget,
            resident,
        );
    }
}

/// Replaces `sift_f2s_refresh_budget_init` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb`, `root_cx`, and `spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_budget_init(
    rb: *mut CSiftScopeRefreshBudget,
    root_cx: *mut HostMemCtx,
    total_budget: u64,
    spec: *mut c_void,
) {
    // SAFETY: forwards to prepare + bind.
    unsafe {
        sift_f2s_refresh_budget_prepare(rb, root_cx, total_budget);
        sift_f2s_refresh_budget_bind(rb, spec);
    }
}

/// Replaces `sift_f2s_refresh_member_cap` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` may be null or a valid `SiftScopeRefreshBudget` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_member_cap(rb: *const CSiftScopeRefreshBudget) -> u32 {
    let mut base_raw = 0u64;
    // SAFETY: reads maintenance mem budget.
    unsafe { sift_f2b_hook_budget_member_cap_env(&mut base_raw) };
    let base_cap = base_raw.min((MAX_ALLOC_SIZE as u64) / 64);
    let val = if rb.is_null() {
        base_cap
    } else {
        // SAFETY: `rb` is non-null.
        let b = unsafe { &*rb };
        if b.root_cx.is_null() || b.total_budget == 0 {
            base_cap
        } else {
            // SAFETY: reads live allocated bytes.
            let live = b
                .pool_budget
                .used
                .max(unsafe { sift_f2b_hook_mcxt_allocated(b.root_cx as *mut c_void) });
            let avail = b.total_budget.saturating_sub(live);
            base_cap.min((avail / 64).max(64))
        }
    };
    // SAFETY: applies configured testing/runtime limit override.
    unsafe { sift_f2b_hook_budget_limit_or_members(val) as u32 }
}

/// Replaces `sift_f2s_refresh_pair_cap` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` may be null or a valid `SiftScopeRefreshBudget` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_pair_cap(rb: *const CSiftScopeRefreshBudget) -> u64 {
    // SAFETY: reads base pair cap from maintenance budget.
    let base_cap = unsafe { sift_f2b_hook_budget_pair_cap_base() }.max(256);
    if rb.is_null() {
        return base_cap;
    }
    // SAFETY: `rb` is non-null.
    let b = unsafe { &*rb };
    if b.root_cx.is_null() || b.total_budget == 0 {
        return base_cap;
    }
    // SAFETY: reads live allocated bytes.
    let live = b
        .pool_budget
        .used
        .max(unsafe { sift_f2b_hook_mcxt_allocated(b.root_cx as *mut c_void) });
    let avail = b.total_budget.saturating_sub(live);
    base_cap.min((avail / 64).max(256))
}

/// Replaces `sift_f2s_refresh_budget_attach` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb`, `obj`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_refresh_budget_attach(
    rb: *mut CSiftScopeRefreshBudget,
    obj: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rb` is valid.
        let b = unsafe { &mut *rb };
        crate::guard::host_try(|eb| {
            // SAFETY: initializes object output and attaches pool budget.
            unsafe { sift_f2b_hook_budget_attach(obj, b.pool_limit, &raw mut b.pool_budget, eb) }
        })
    })
}

/// Replaces `sift_f2s_refresh_cap_diff` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `diff` must be a valid `SiftF2PartDiff` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_cap_diff(diff: *mut CSiftF2PartDiff, cap: u64) -> bool {
    // SAFETY: `diff` is valid.
    let d = unsafe { &mut *diff };
    let min_take = d.min_added.max(1);
    if cap == 0 || d.nadded <= min_take || d.added_bytes.is_null() {
        return false;
    }
    let mut take = 0u32;
    let mut bytes = 0u64;
    for i in 0..d.nadded {
        // SAFETY: `i < d.nadded`.
        let pb = unsafe { *d.added_bytes.add(i as usize) }.max(BLCKSZ as u64);
        if take >= min_take && bytes.saturating_add(pb) > cap {
            break;
        }
        bytes = bytes.saturating_add(pb);
        take += 1;
    }
    if take >= d.nadded {
        return false;
    }
    d.nadded = take;
    d.nbridged = 0;
    d.bridged_rows = 0;
    d.partial = true;
    // SAFETY: optional debug log under `SIFT_TESTING`.
    unsafe { sift_f2b_hook_budget_log_slice(take, 0, bytes, cap, false) };
    true
}

/// Replaces `sift_f2s_refresh_hold_after` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `diff` must be a valid `SiftF2PartDiff` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_refresh_hold_after(
    diff: *mut CSiftF2PartDiff,
    frontier: u64,
) -> bool {
    // SAFETY: `diff` is valid.
    let d = unsafe { &mut *diff };
    if frontier == 0 || d.nretired > 0 {
        return false;
    }
    let mut kept = 0u32;
    for i in 0..d.nadded {
        // SAFETY: `i < d.nadded`.
        let entry = unsafe { *d.added.add(i as usize) };
        if entry.part_gen <= frontier {
            // SAFETY: `kept <= i < d.nadded`.
            unsafe {
                *d.added_bytes.add(kept as usize) = *d.added_bytes.add(i as usize);
                *d.added.add(kept as usize) = entry;
            }
            kept += 1;
        }
    }
    if kept == d.nadded {
        return false;
    }
    d.nadded = kept;
    true
}

/// Replaces `sift_f2s_input_slice_budget` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rel`, `partial_out`, `out_ptr`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_input_slice_budget(
    rel: *mut c_void,
    full: *const c_void,
    mr: *const c_void,
    cap: u64,
    partial_out: *mut bool,
    total_out: *mut u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: initializes output flags.
        unsafe {
            *partial_out = false;
            if !total_out.is_null() {
                *total_out = 0;
            }
            *out_ptr = ptr::null_mut();
        }
        if cap == 0 {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: slices `SiftScopeInput` prefix within budget `cap`.
            unsafe {
                sift_f2b_hook_input_slice_budget_run(
                    rel,
                    full,
                    mr,
                    cap,
                    partial_out,
                    total_out,
                    out_ptr,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2_scope_request_refresh` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rel`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_request_refresh(
    rel: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks all scopes on `rel` and queues P1/P2 maintenance refresh if due.
            unsafe { sift_f2b_hook_request_refresh_run(rel, ok_out, eb) }
        })
    })
}
