//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/refresh_diff.c`
//! - `src/col/f2/scope/budget.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, HostRel};

use crate::scope::store::MAX_ALLOC_SIZE;
use crate::scope::store::spill_handoff::CSiftScopePoolBudget;

use sift_abi::pg::BLCKSZ;
use sift_pg_agg_plan::plan::maint::inspect::SIFT_MEM_SOFT_PCT;
const SIFT_SCOPE_DUE_MAX_ROWS: u64 = 2_000_000;
use crate::f2::consts::SIFT_SCOPE_DUE_PAIR_EDITS;
use crate::f2::scope::common::{SIFT_SCOPE_FRESH, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS};
const SIFT_SCOPE_DUE: i32 = 1;
use crate::f2::scope::common::SIFT_SCOPE_URGENT;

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

use crate::scope::store::cow::root::sift_f2s_obj_limit;

use crate::scope::store::over::rt::sift_f2s_overlay_rows;
use crate::scope::store::pg_leaf::sift_pg_mcxt_allocated as sift_f2b_hook_mcxt_allocated;
use crate::scope::store::refresh::rt::sift_f2b_hook_budget_attach;
use crate::scope::store::refresh::rt::sift_f2b_hook_budget_bind_spec;
use crate::scope::store::refresh::rt::sift_f2b_hook_budget_limit_or_members;
use crate::scope::store::refresh::rt::sift_f2b_hook_budget_log_slice;
use crate::scope::store::refresh::rt::sift_f2b_hook_budget_member_cap_env;
use crate::scope::store::refresh::rt::sift_f2b_hook_budget_pair_cap_base;
use crate::scope::store::refresh::rt::sift_f2b_hook_input_slice_budget_run;
use crate::scope::store::refresh::rt::sift_f2b_hook_temp_file_limit;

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
pub(crate) unsafe fn sift_f2s_due(d: *const CSiftF2PartDiff, changed_pairs: u32) -> i32 {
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
pub(crate) unsafe fn sift_f2s_diff_unchanged(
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

pub(crate) use crate::scope::store::refresh::rt::sift_f2b_hook_part_shape_run as sift_rs_f2b_part_shape;

pub(crate) use crate::scope::store::refresh::rt::sift_f2b_hook_diff_parts_run as sift_rs_f2b_diff_parts_with_mode;

/* ---- 2. budget.c ---- */

/// Replaces `sift_f2s_refresh_budget_prepare` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` and `root_cx` must be valid pointers.
pub(crate) unsafe fn sift_f2s_refresh_budget_prepare(
    rb: *mut CSiftScopeRefreshBudget,
    root_cx: *mut HostMemCtx,
    total_budget: u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (tfl, resident, obj_cap) = (
            sift_f2b_hook_temp_file_limit(),
            sift_f2b_hook_mcxt_allocated(root_cx as *mut HostMemCtx),
            sift_f2s_obj_limit(),
        );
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
                live_cx: root_cx as *mut HostMemCtx,
            },
        };
    }
}

/// Replaces `sift_f2s_refresh_budget_bind` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` and `spec` must be valid pointers.
pub(crate) unsafe fn sift_f2s_refresh_budget_bind(
    rb: *mut CSiftScopeRefreshBudget,
    spec: *mut c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let b = &mut *rb;
        let total_budget = b.total_budget;
        let (tfl, cx_live, obj_cap) = (
            sift_f2b_hook_temp_file_limit(),
            sift_f2b_hook_mcxt_allocated(b.root_cx as *mut HostMemCtx),
            sift_f2s_obj_limit(),
        );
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

        sift_f2b_hook_budget_bind_spec(
            spec.cast(),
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
pub(crate) unsafe fn sift_f2s_refresh_budget_init(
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
pub(crate) unsafe fn sift_f2s_refresh_member_cap(rb: *const CSiftScopeRefreshBudget) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut base_raw = 0u64;
        sift_f2b_hook_budget_member_cap_env(&mut base_raw);
        let base_cap = base_raw.min((MAX_ALLOC_SIZE as u64) / 64);
        let val = if rb.is_null() {
            base_cap
        } else {
            let b = &*rb;
            if b.root_cx.is_null() || b.total_budget == 0 {
                base_cap
            } else {
                let live = b
                    .pool_budget
                    .used
                    .max(sift_f2b_hook_mcxt_allocated(b.root_cx as *mut HostMemCtx));
                let avail = b.total_budget.saturating_sub(live);
                base_cap.min((avail / 64).max(64))
            }
        };
        sift_f2b_hook_budget_limit_or_members(val) as u32
    }
}

/// Replaces `sift_f2s_refresh_pair_cap` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb` may be null or a valid `SiftScopeRefreshBudget` pointer.
pub(crate) unsafe fn sift_f2s_refresh_pair_cap(rb: *const CSiftScopeRefreshBudget) -> u64 {
    let base_cap = sift_f2b_hook_budget_pair_cap_base().max(256);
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
        .max(unsafe { sift_f2b_hook_mcxt_allocated(b.root_cx as *mut HostMemCtx) });
    let avail = b.total_budget.saturating_sub(live);
    base_cap.min((avail / 64).max(256))
}

/// Replaces `sift_f2s_refresh_budget_attach` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rb`, `obj` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_refresh_budget_attach(
    rb: *mut CSiftScopeRefreshBudget,
    obj: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let b = &mut *rb;

        sift_pg_base::host_result!(sift_f2b_hook_budget_attach(
            obj,
            b.pool_limit,
            &raw mut b.pool_budget
        ))
    }
}

/// Replaces `sift_f2s_refresh_cap_diff` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `diff` must be a valid `SiftF2PartDiff` pointer.
pub(crate) unsafe fn sift_f2s_refresh_cap_diff(diff: *mut CSiftF2PartDiff, cap: u64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = &mut *diff;
        let min_take = d.min_added.max(1);
        if cap == 0 || d.nadded <= min_take || d.added_bytes.is_null() {
            return false;
        }
        let mut take = 0u32;
        let mut bytes = 0u64;
        for i in 0..d.nadded {
            let pb = (*d.added_bytes.add(i as usize)).max(BLCKSZ as u64);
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
        sift_f2b_hook_budget_log_slice(take, 0, bytes, cap, false);
        true
    }
}

/// Replaces `sift_f2s_refresh_hold_after` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `diff` must be a valid `SiftF2PartDiff` pointer.
pub(crate) unsafe fn sift_f2s_refresh_hold_after(
    diff: *mut CSiftF2PartDiff,
    frontier: u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = &mut *diff;
        if frontier == 0 || d.nretired > 0 {
            return false;
        }
        let mut kept = 0u32;
        for i in 0..d.nadded {
            let entry = *d.added.add(i as usize);
            if entry.part_gen <= frontier {
                *d.added_bytes.add(kept as usize) = *d.added_bytes.add(i as usize);
                *d.added.add(kept as usize) = entry;

                kept += 1;
            }
        }
        if kept == d.nadded {
            return false;
        }
        d.nadded = kept;
        true
    }
}

/// Replaces `sift_f2s_input_slice_budget` (`src/col/f2/scope/budget.c`).
///
/// # Safety
/// `rel`, `partial_out`, `out_ptr` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_input_slice_budget(
    rel: *mut HostRel,
    full: *const c_void,
    mr: *const c_void,
    cap: u64,
    partial_out: *mut bool,
    total_out: *mut u32,
    out_ptr: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *partial_out = false;
        sift_pg_base::guard::write_opt(total_out, 0);
        *out_ptr = ptr::null_mut();

        if cap == 0 {
            return Ok(());
        }

        host_result!(sift_f2b_hook_input_slice_budget_run(
            rel,
            full,
            mr,
            cap,
            partial_out,
            total_out,
            out_ptr
        ))
    }
}

pub(crate) use crate::scope::store::refresh::rt::sift_f2b_hook_request_refresh_run as sift_rs_f2b_request_refresh;
