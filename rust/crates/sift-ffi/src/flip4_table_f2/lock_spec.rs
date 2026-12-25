//! Thin C-ABI FFI shim for speculative/staged insert state (`src/table/f2/spec.c`,
//! `src/table/f2/staged.c`, `src/table/f2/lock/staged.c`), backed by
//! `#![forbid(unsafe_code)]` `sift_table_f2::lock`.

use core::ffi::c_int;

use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    RowLockEntry, SpecProbe, rowlock_dirty_probe_entry, rowlock_peek_entry, rowlock_range_bounds,
    rowlock_stage_range, spec_aborted, spec_end, spec_flushed, spec_probe, spec_stage,
    spec_succeeded,
};

use super::CSiftRowLockPeek;
use super::lock_touched::collect_staged_tids_for;
use crate::guard::opt_slice_mut;

/// C enum `SiftSpecProbe` values (`src/table/f2/spec.h`).
pub const SIFT_SPEC_NONE: c_int = 0;
pub const SIFT_SPEC_ACTIVE: c_int = 1;
pub const SIFT_SPEC_ENDED: c_int = 2;

/// Marks a row entry as staged by `inserter` with optional speculative `token`.
///
/// # Safety
/// `e` must point to a valid, exclusively-locked `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spec_stage(e: *mut RowLockEntry, inserter: u64, token: u32) {
    // SAFETY: caller passes a valid mutable `SiftRowLockEntry` pointer.
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_stage(entry, inserter, token);
    }
}

/// Clears the speculative bit and reports whether a probe requested a flush.
///
/// # Safety
/// `e` must point to a valid, exclusively-locked `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spec_succeeded(e: *mut RowLockEntry) -> bool {
    // SAFETY: caller passes a valid mutable `SiftRowLockEntry` pointer.
    unsafe { e.as_mut() }.is_some_and(spec_succeeded)
}

/// Clears staged-insert flags once the backend's stage has been flushed to disk.
///
/// # Safety
/// `e` must point to a valid, exclusively-locked `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spec_flushed(e: *mut RowLockEntry) {
    // SAFETY: caller passes a valid mutable `SiftRowLockEntry` pointer.
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_flushed(entry);
    }
}

/// Undoes a speculative/staged insertion on abort.
///
/// # Safety
/// `e` must point to a valid, exclusively-locked `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spec_aborted(e: *mut RowLockEntry) {
    // SAFETY: caller passes a valid mutable `SiftRowLockEntry` pointer.
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_aborted(entry);
    }
}

/// Probes a row entry for a staged/speculative insert.
///
/// # Safety
/// `e` must be valid; `xmin` and `token` must be valid writable pointers when `Active` is possible.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spec_probe(
    e: *mut RowLockEntry,
    inserter_running: bool,
    xmin: *mut u32,
    token: *mut u32,
) -> c_int {
    // SAFETY: caller guarantees `e` and non-null output pointers are writable.
    unsafe {
        let Some(entry) = e.as_mut() else {
            return SIFT_SPEC_NONE;
        };
        match spec_probe(entry, inserter_running) {
            SpecProbe::None => SIFT_SPEC_NONE,
            SpecProbe::Ended => SIFT_SPEC_ENDED,
            SpecProbe::Active {
                xmin: x,
                token: tok,
            } => {
                if !xmin.is_null() {
                    *xmin = x;
                }
                if !token.is_null() {
                    *token = tok;
                }
                SIFT_SPEC_ACTIVE
            }
        }
    }
}

/// Drops a staged mark when its owning `xid` ends.
///
/// # Safety
/// `e` must point to a valid, exclusively-locked `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spec_end(e: *mut RowLockEntry, xid: u32) {
    // SAFETY: caller passes a valid mutable `SiftRowLockEntry` pointer.
    if let Some(entry) = unsafe { e.as_mut() } {
        spec_end(entry, xid);
    }
}

/// Packs `(lo & 0xFFFF) << 16 | (hi & 0xFFFF)` for staged vblock ranges.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rowlock_range_bounds(lo: u64, hi: u64) -> u64 {
    rowlock_range_bounds(lo, hi)
}

/// Widens a staged-insert range on `e` by `bounds`, returning false on conflict.
///
/// # Safety
/// `e` must point to a valid, exclusively-locked `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowlock_stage_range(
    e: *mut RowLockEntry,
    xid: u64,
    bounds: u64,
) -> bool {
    // SAFETY: caller passes a valid mutable `SiftRowLockEntry` pointer.
    unsafe { e.as_mut() }.is_some_and(|entry| rowlock_stage_range(entry, xid, bounds))
}

/// Extracts `SiftRowLockPeek` fields from a locked `RowLockEntry`.
///
/// # Safety
/// `e` must be null or point to a valid `SiftRowLockEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_peek_entry(e: *const RowLockEntry) -> CSiftRowLockPeek {
    // SAFETY: caller holds stripe lock over `e`.
    unsafe { e.as_ref() }.map_or_else(CSiftRowLockPeek::default, |entry| {
        let p = rowlock_peek_entry(entry);
        CSiftRowLockPeek {
            locker: p.locker,
            delta_xid: p.delta_xid,
            delta_cid: p.delta_cid,
        }
    })
}

/// Extracts speculative token and uncommitted updater XID from a locked `RowLockEntry`.
///
/// # Safety
/// `e`, `spec_token_out`, and `updater_out` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_dirty_probe_entry(
    e: *const RowLockEntry,
    spec_token_out: *mut u32,
    updater_out: *mut u32,
) {
    // SAFETY: caller holds stripe shared lock over `e` and guarantees non-null outputs are writable.
    unsafe {
        let (tok, upd) = e.as_ref().map_or((0, 0), rowlock_dirty_probe_entry);
        if !spec_token_out.is_null() {
            *spec_token_out = tok;
        }
        if !updater_out.is_null() {
            *updater_out = upd;
        }
    }
}

/// Collects all staged (`part_id == 0`) TIDs belonging to `loc` from the backend's
/// touched-row table into `out_tids` (up to `cap`), returning the number written.
///
/// # Safety
/// `loc` must be valid; `out_tids` must have capacity for at least `cap` `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_staged_collect(
    loc: *const RelFileLocator,
    out_tids: *mut u64,
    cap: u32,
) -> u32 {
    // SAFETY: caller guarantees `loc` is valid and `out_tids` has `cap` writable elements when non-null.
    let (Some(&loc_ref), dst) = (unsafe { (loc.as_ref(), opt_slice_mut(out_tids, cap as usize)) })
    else {
        return 0;
    };
    if dst.is_empty() {
        return 0;
    }
    collect_staged_tids_for(loc_ref, dst)
}
