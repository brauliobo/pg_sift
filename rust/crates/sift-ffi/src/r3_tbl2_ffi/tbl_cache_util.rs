//! Live C-ABI FFI shims for Format 2 `RowIndex`, granule dense-TID filter,
//! orphan-batch admitted TID set, VM clear-range batching, and table utility
//! option classification, backed by `#![forbid(unsafe_code)]`
//! `sift-table-am::cache_util_engine`.

use core::ffi::{c_char, c_int, c_void};

use sift_table_am::cache_util_engine::{
    F2OrphanBatch, F2RowIndex, classify_alter_index_opt, granule_holds_all_tids,
    mark_dense_vblock_seen, vm_clear_ranges_page_batches, vm_clear_ranges_stripe_mask,
};
use sift_table_am::vm_plan::{SIFT_TBL_OFFMASK_WORDS, SIFT_VM_WORDS_PER_PAGE};
use sift_table_f2::pending_probe::{PageFault, PendDelRec, PendingProbe, Step};

use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_tbl2_ffi::cstr_str;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CClearRange {
    pub lo: u32,
    pub hi: u32,
}

// ============================================================================
// Pending-delete probe (`src/table/f2/pending_probe.h`)
// ============================================================================

const PROBE_FOUND: c_int = 0;
const PROBE_DONE: c_int = -1;
const PROBE_LOAD: c_int = -2;

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_pend_probe_new() -> *mut PendingProbe {
    Box::into_raw(Box::new(PendingProbe::default()))
}

/// # Safety
/// `probe` must come from `sift_rs_pend_probe_new` and not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pend_probe_free(probe: *mut PendingProbe) {
    // SAFETY: created by `Box::into_raw`.
    drop(unsafe { Box::from_raw(probe) });
}

/// Returns why the page is invalid, or null.
///
/// # Safety
/// `probe` is live and `recs` holds `held` records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pend_probe_page(
    probe: *mut PendingProbe,
    blk: u32,
    recs: *const PendDelRec,
    held: usize,
    nrecs: u16,
) -> *const c_char {
    // SAFETY: the caller's contract.
    let (probe, recs) = unsafe { (&mut *probe, opt_slice(recs, held)) };
    let why = match probe.push_page(blk, recs, nrecs) {
        Ok(()) => return core::ptr::null(),
        Err(PageFault::Pair) => c"Invalid pending delete pair",
        Err(PageFault::Run) => c"Invalid pending delete run",
        Err(PageFault::Count) => c"Invalid pending delete count",
    };
    why.as_ptr()
}

/// # Safety
/// `probe` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pend_probe_seal(probe: *mut PendingProbe, reverse: bool) {
    // SAFETY: the caller's contract.
    unsafe { &mut *probe }.seal(reverse);
}

/// # Safety
/// `probe` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pend_probe_start(probe: *mut PendingProbe, tid: u64) {
    // SAFETY: the caller's contract.
    unsafe { &mut *probe }.start(tid);
}

/// # Safety
/// `probe` is live, `pair` holds two records, the other outputs are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pend_probe_step(
    probe: *mut PendingProbe,
    pair: *mut PendDelRec,
    count: *mut c_int,
    blk: *mut u32,
    held: *mut usize,
) -> c_int {
    // SAFETY: the caller's contract.
    let (probe, pair) = unsafe { (&mut *probe, opt_slice_mut(pair, 2)) };
    match probe.step() {
        Step::Found {
            pair: found,
            count: n,
        } => {
            pair.copy_from_slice(&found);
            // SAFETY: the caller's contract.
            unsafe { *count = n as c_int };
            PROBE_FOUND
        }
        Step::Load { blk: b, held: h } => {
            // SAFETY: the caller's contract.
            unsafe { (*blk, *held) = (b, usize::from(h)) };
            PROBE_LOAD
        }
        Step::Done => PROBE_DONE,
    }
}

/// # Safety
/// `probe` is live and `recs` holds `held` records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pend_probe_load(
    probe: *mut PendingProbe,
    recs: *const PendDelRec,
    held: usize,
) {
    // SAFETY: the caller's contract.
    let (probe, recs) = unsafe { (&mut *probe, opt_slice(recs, held)) };
    probe.load(recs);
}

// ============================================================================
// 1. Chain-cache `F2RowIndex` (`src/table/f2/cache_pg.c`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2_rowix_new() -> *mut c_void {
    Box::into_raw(Box::new(F2RowIndex::default())).cast::<c_void>()
}

/// # Safety
/// `ix` must be null or returned by `sift_rs_f2_rowix_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_rowix_free(ix: *mut c_void) {
    if !ix.is_null() {
        // SAFETY: created via `Box::into_raw`.
        let _ = unsafe { Box::from_raw(ix.cast::<F2RowIndex>()) };
    }
}

/// # Safety
/// `ix` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_rowix_push(ix: *mut c_void, key: u64, idx: c_int, skip: bool) {
    if ix.is_null() {
        return;
    }
    // SAFETY: `ix` is a valid `F2RowIndex`.
    let r = unsafe { &mut *ix.cast::<F2RowIndex>() };
    if skip {
        r.push_skipped(idx);
    } else {
        r.push(key, idx);
    }
}

/// # Safety
/// `ix` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_rowix_newest(ix: *const c_void, key: u64) -> c_int {
    if ix.is_null() {
        return -1;
    }
    // SAFETY: `ix` is a valid `F2RowIndex`.
    unsafe { &*ix.cast::<F2RowIndex>() }.newest(key)
}

/// # Safety
/// `ix` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_rowix_prev(ix: *const c_void, idx: c_int) -> c_int {
    if ix.is_null() {
        return -1;
    }
    // SAFETY: `ix` is a valid `F2RowIndex`.
    unsafe { &*ix.cast::<F2RowIndex>() }.prev(idx)
}

/// Dense granule TID fast-path (`r3_holds_all_tids` + `mark_dense_vblock_seen` in `cache_pg.c`).
///
/// # Safety
/// `seen` must point to `SIFT_TBL_OFFMASK_WORDS` writable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_dense_vblock_mark(
    tid_min: u64,
    tid_max: u64,
    nrows: u16,
    vb: u32,
    seen: *mut u64,
) -> bool {
    if !granule_holds_all_tids(tid_min, tid_max, nrows) {
        return false;
    }
    if !seen.is_null() {
        let mut arr = [0u64; SIFT_TBL_OFFMASK_WORDS];
        // SAFETY: caller provides `SIFT_TBL_OFFMASK_WORDS` readable/writable words.
        let out = unsafe { opt_slice_mut(seen, SIFT_TBL_OFFMASK_WORDS) };
        arr.copy_from_slice(out);
        mark_dense_vblock_seen(tid_min, tid_max, vb, &mut arr);
        out.copy_from_slice(&arr);
    }
    true
}

// ============================================================================
// 2. Orphan Batch & VM Clear-Range Planner (`src/table/f2/vm/pg_bridge.c`)
// ============================================================================

pub fn sift_rs_f2_orphan_batch_new(limit: u64) -> *mut c_void {
    Box::into_raw(Box::new(F2OrphanBatch::new(limit))).cast::<c_void>()
}

/// # Safety
/// `b` must be valid; `deferred_out` may be null.
pub unsafe fn sift_rs_f2_orphan_batch_take(
    b: *mut c_void,
    tid: u64,
    deferred_out: *mut bool,
) -> bool {
    if b.is_null() {
        return true;
    }
    // SAFETY: `b` is a valid `F2OrphanBatch`.
    let ob = unsafe { &mut *b.cast::<F2OrphanBatch>() };
    let ok = ob.take(tid);
    if !deferred_out.is_null() {
        // SAFETY: caller provides writable `deferred_out`.
        unsafe { *deferred_out = ob.deferred };
    }
    ok
}

/// # Safety
/// `b` must be null or returned by `sift_rs_f2_orphan_batch_new`.
pub unsafe fn sift_rs_f2_orphan_batch_free(b: *mut c_void) {
    if !b.is_null() {
        // SAFETY: created via `Box::into_raw`.
        let _ = unsafe { Box::from_raw(b.cast::<F2OrphanBatch>()) };
    }
}

/// Returns the stripe bitmask for merged VM clear ranges (`sift_tbl_vm_clear_ranges`).
///
/// # Safety
/// `ranges` must cover `n` readable entries.
pub unsafe fn sift_rs_f2_vm_clear_stripes(ranges: *const CClearRange, n: c_int) -> u32 {
    // SAFETY: caller provides `n` readable `CClearRange`s.
    let rs = unsafe { opt_slice(ranges, n.max(0) as usize) };
    let pairs: Vec<(u32, u32)> = rs.iter().map(|r| (r.lo, r.hi)).collect();
    vm_clear_ranges_stripe_mask(&pairs)
}

/// Runs VM clear-range page batching, invoking `apply_cb(ctx, base, words)` per VM page.
/// Stops early if `apply_cb` returns `false`.
///
/// # Safety
/// `ranges` must cover `n` readable entries; `apply_cb` must be valid.
pub unsafe fn sift_rs_f2_vm_clear_pages(
    ranges: *const CClearRange,
    n: c_int,
    apply_cb: Option<unsafe extern "C" fn(*mut c_void, u64, *const u64) -> bool>,
    ctx: *mut c_void,
) {
    // SAFETY: caller provides `n` readable `CClearRange`s.
    let rs = unsafe { opt_slice(ranges, n.max(0) as usize) };
    let pairs: Vec<(u32, u32)> = rs.iter().map(|r| (r.lo, r.hi)).collect();
    let batches = vm_clear_ranges_page_batches(&pairs);
    if let Some(cb) = apply_cb {
        for (base, words) in batches {
            let _: [u64; SIFT_VM_WORDS_PER_PAGE] = words;
            // SAFETY: `words` stays alive for this synchronous callback.
            if !unsafe { cb(ctx, base, words.as_ptr()) } {
                break;
            }
        }
    }
}

// ============================================================================
// 3. Table Utility `ALTER INDEX` Option Classifier (`src/table/pg_ext.c`)
// ============================================================================

/// Classifies one `ALTER INDEX` option (`alter_index_options_c`).
///
/// # Safety
/// `name` and optional `arg_val` must be NUL-terminated C strings; output flags must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn classify_idx_opt_raw(
    name: *const c_char,
    arg_val: *const c_char,
    is_maint: bool,
    tuning: &mut bool,
    rebind: &mut bool,
    sdef: &mut bool,
    track_lock: &mut c_int,
) {
    // SAFETY: caller guarantees valid C strings.
    let nm = unsafe { cstr_str(name) };
    let arg = if arg_val.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `arg_val` is a valid NUL-terminated C string.
        Some(unsafe { cstr_str(arg_val) })
    };
    let ev = classify_alter_index_opt(nm, arg, is_maint);
    if ev.is_maint {
        return;
    }
    *tuning = false;
    *rebind |= ev.sets_rebind;
    *sdef |= ev.sets_def;
    if ev.track_changes_lock != 0 {
        *track_lock = ev.track_changes_lock;
    }
}
