//! Live C-ABI cutover for `store_update`, `check_dir_result`, `sift_wal_flush_inserted`,
//! and `SIFT_TESTING` fault injection in `src/core/f1/store/store.c` (deleted).

#[cfg(feature = "testing")]
use crate::f1::store::shims::{sift_f1c_test_is_bgworker, sift_f1c_test_sigkill};
use crate::f1::store::store::rel_name;
use crate::guard::opt_slice;
use core::ffi::c_void;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;

use crate::f1::common::invariant_err;
use crate::f1::common::limit_err;
use crate::f1::store::types::CSiftSegEntry;
use crate::ffi_guard;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_space_crash: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_space_error: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fail_pages: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_max_extents: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_run_gap: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_crash_dir: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_crash_kind: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_crash_worker: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_crash_chain: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dir_updates: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_crash_clear: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_clears: AtomicI32 = AtomicI32::new(0);

#[cfg(feature = "testing")]
static DIR_BOOKS_PENDING: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
static DIR_WAIT_PENDING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {

    #[cfg(feature = "testing")]
    #[cfg(feature = "testing")]
    fn sift_test_wait(gate: i32);
}

/// Validates the mutator's result (`check_dir_result` in `store.c`).
///
/// # Safety
/// `segs` must be readable for `nsegs` elements when `nsegs > 0`; `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_check_dir_result(
    index: *mut c_void,
    before_magic: u32,
    before_hwm: u32,
    before_fl_head: u32,
    before_next_gen: u64,
    after_magic: u32,
    after_hwm: u32,
    after_fl_head: u32,
    after_next_gen: u64,
    segs: *const CSiftSegEntry,
    nsegs: i32,
    limit: i32,
    max_fmt: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if after_magic != before_magic
            || after_hwm != before_hwm
            || after_fl_head != before_fl_head
            || after_next_gen < before_next_gen
        {
            return Err(invariant_err(
                "sift: invalid directory update: allocation state changed",
            ));
        }
        if nsegs > limit {
            return Err(limit_err(
                format!(
                    "sift index \"{}\" cannot hold more than {limit} segments",
                    rel_name(index)
                ),
                "",
                "Run sift.merge() on the index.",
            ));
        }
        // SAFETY: caller guarantees `segs` holds `nsegs` readable entries.
        let slice = unsafe { opt_slice(segs, nsegs.max(0) as usize) };
        let mut seen = HashSet::with_capacity(slice.len());
        for s in slice {
            if s.kind < SiftSegKind::Immutable as u8 || s.kind > SiftSegKind::ValRun as u8 {
                return Err(invariant_err(
                    "sift: invalid directory update: invalid segment kind",
                ));
            }
            if s.generation == 0 || s.generation >= after_next_gen {
                return Err(invariant_err(
                    "sift: invalid directory update: segment generation was not reserved",
                ));
            }
            if s.format > max_fmt {
                return Err(invariant_err(
                    "sift: invalid directory update: unknown segment format",
                ));
            }
            if !seen.insert(s.generation) {
                return Err(invariant_err(
                    "sift: invalid directory update: duplicate segment generation",
                ));
            }
        }
        Ok(())
    })
}

/// Computes `seg_minor` for a directory segment entry (`store.c`).
pub extern "C" fn sift_rs_f1_seg_minor(
    is_bm25_am: bool,
    kind: u8,
    format: u8,
    flags: u16,
    bm25_max: u16,
    col_wbufkey: u8,
    minor_wbufkey: u16,
    seg_vers_flag: u16,
    minor_vers: u16,
    minor_base: u16,
) -> u16 {
    if is_bm25_am {
        return u16::from(format).min(bm25_max);
    }
    let is_wbuf = kind == SiftSegKind::WbufOpen as u8 || kind == SiftSegKind::WbufSealed as u8;
    if is_wbuf && format >= col_wbufkey {
        return minor_wbufkey;
    }
    if (flags & seg_vers_flag) != 0 {
        minor_vers
    } else {
        minor_base
    }
}

#[cfg(feature = "testing")]
fn dir_fault_match(after: bool) -> bool {
    let crash_dir = sift_test_crash_dir.load(Ordering::Relaxed);
    if crash_dir == 0 {
        return false;
    }
    // SAFETY: queries backend process role from PG C helper.
    if unsafe { sift_f1c_test_is_bgworker() } != sift_test_crash_worker.load(Ordering::Relaxed) {
        return false;
    }
    let updates = sift_test_dir_updates.load(Ordering::Relaxed);
    let target = if after { -updates } else { updates };
    crash_dir == target
}

#[cfg(feature = "testing")]
fn dir_fault_here(after: bool) -> bool {
    dir_fault_match(after) && (after || !sift_test_crash_chain.load(Ordering::Relaxed))
}

#[cfg(feature = "testing")]
fn dir_wait() {
    if crate::r3_core_ffi::errctx_extlock::sift_extension_any_held() {
        DIR_WAIT_PENDING.store(true, Ordering::Relaxed);
    } else {
        // SAFETY: enters test wait gate.
        unsafe { sift_test_wait(13) };
    }
}

#[unsafe(no_mangle)]
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_space_test_point(phase: i32) {
    if sift_test_space_crash.load(Ordering::Relaxed) == phase {
        // SAFETY: invokes test fault-injection SIGKILL helper.
        unsafe { sift_f1c_test_sigkill(0, 0, phase, 0) };
    }
}

#[unsafe(no_mangle)]
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_dir_test_unlocked() {
    if !DIR_WAIT_PENDING.swap(false, Ordering::Relaxed) {
        return;
    }
    // SAFETY: enters test wait gate after extension lock released.
    unsafe { sift_test_wait(13) };
}

#[unsafe(no_mangle)]
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_dir_test_enter() {
    sift_test_dir_updates.fetch_add(1, Ordering::Relaxed);
    DIR_BOOKS_PENDING.store(false, Ordering::Relaxed);
    if sift_test_crash_kind.load(Ordering::Relaxed) == 2 && dir_fault_here(false) {
        dir_wait();
    }
}

/// Evaluates chain fault point; returns `true` when C should run `sigkill/fault_error(kind, 1, updates)`.
///
/// # Safety
/// `kind_out` and `updates_out` must be writable when non-null.
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_f1_dir_test_chain_point(
    kind_out: *mut i32,
    updates_out: *mut i32,
) -> bool {
    if !sift_test_crash_chain.load(Ordering::Relaxed) || !dir_fault_match(false) {
        return false;
    }
    // SAFETY: caller guarantees non-null out pointers are writable.
    unsafe {
        if !kind_out.is_null() {
            *kind_out = sift_test_crash_kind.load(Ordering::Relaxed);
        }
        if !updates_out.is_null() {
            *updates_out = sift_test_dir_updates.load(Ordering::Relaxed);
        }
    }
    true
}

/// Evaluates `sift_store_dir_test_leave`; returns `1` for `fault_error(true, updates)` on C side, `0` otherwise.
///
/// # Safety
/// `updates_out` must be writable when non-null.
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_f1_dir_test_leave(publish: bool, updates_out: *mut i32) -> i32 {
    if !dir_fault_here(true) {
        return 0;
    }
    if publish {
        let kind = sift_test_crash_kind.load(Ordering::Relaxed);
        if kind == 2 {
            dir_wait();
        } else if kind == 1 {
            // SAFETY: caller guarantees non-null `updates_out` is writable.
            if let Some(out) = unsafe { updates_out.as_mut() } {
                *out = sift_test_dir_updates.load(Ordering::Relaxed);
            }
            return 1;
        }
    } else {
        DIR_BOOKS_PENDING.store(true, Ordering::Relaxed);
    }
    0
}

/// Evaluates `sift_store_dir_test_books`; returns `1` for `fault_error(true, updates)` on C side, `0` otherwise.
///
/// # Safety
/// `updates_out` must be writable when non-null.
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_f1_dir_test_books(updates_out: *mut i32) -> i32 {
    if !DIR_BOOKS_PENDING.swap(false, Ordering::Relaxed) {
        return 0;
    }
    let kind = sift_test_crash_kind.load(Ordering::Relaxed);
    if kind == 2 {
        dir_wait();
    } else if kind == 1 {
        // SAFETY: caller guarantees non-null `updates_out` is writable.
        if let Some(out) = unsafe { updates_out.as_mut() } {
            *out = sift_test_dir_updates.load(Ordering::Relaxed);
        }
        return 1;
    }
    0
}

/// Evaluates `sift_store_dir_test_point`; returns `true` when C should run `sigkill/fault_error`.
///
/// # Safety
/// `kind_out`, `msg_kind_out`, and `updates_out` must be writable when non-null.
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_f1_dir_test_point(
    after: bool,
    kind_out: *mut i32,
    msg_kind_out: *mut i32,
    updates_out: *mut i32,
) -> bool {
    let kind = sift_test_crash_kind.load(Ordering::Relaxed);
    if kind == 2 || (kind == 1 && after) || !dir_fault_here(after) {
        return false;
    }
    // SAFETY: caller guarantees non-null out pointers are writable.
    unsafe {
        if !kind_out.is_null() {
            *kind_out = kind;
        }
        if !msg_kind_out.is_null() {
            *msg_kind_out = if after { 3 } else { 2 };
        }
        if !updates_out.is_null() {
            *updates_out = sift_test_dir_updates.load(Ordering::Relaxed);
        }
    }
    true
}

#[unsafe(no_mangle)]
#[cfg(feature = "testing")]
pub extern "C" fn sift_store_clear_test_point() {
    let crash_clear = sift_test_crash_clear.load(Ordering::Relaxed);
    if crash_clear == 0 {
        return;
    }
    // SAFETY: queries backend process role from PG C helper.
    let is_bgw = unsafe { sift_f1c_test_is_bgworker() };
    if is_bgw != sift_test_crash_worker.load(Ordering::Relaxed) {
        return;
    }
    let clears = sift_test_clears.fetch_add(1, Ordering::Relaxed) + 1;
    if clears != crash_clear {
        return;
    }
    // SAFETY: invokes test fault-injection SIGKILL helper.
    unsafe { sift_f1c_test_sigkill(0, 4, clears, 0) };
}
