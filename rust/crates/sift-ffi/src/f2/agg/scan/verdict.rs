//! C-ABI FFI cutover for `src/col/f2/scan/verdict.c` (`col/f2/scan/int.h`):
//! - `sift_f2_row_verdict`
//! - `sift_f2_heap_verdict`
//! - `sift_f2_scan_few_rows`
//! - `sift_f2_scan_window`
//! - `sift_f2_scan_rows_to`
//!
//! (`sift_f2_sink_verdict` stays as a 10-line C shell in `f2e_pg_hooks.c` so `ereport(ERROR)`
//! never unwinds across a Rust stack frame.)

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_f2e_pg_f2scan_verdict_view;
use core::ffi::{c_int, c_void};
use core::slice;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use crate::f2e_f2agg_ffi::pred::{CColView, CSiftPredSet, V_MAYBE, V_NO, V_YES, sift_f2_pred_row};
use sift_abi::col::SIFT_COLOP_IIN;

const SIFT_F2_HEAP_DECIDE_ROWS: u32 = 64;

/// C-ABI mirror of `SiftF2RowWin` (`src/col/f2/scan/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2RowWin {
    pub lo: u16,
    pub hi: u16,
    pub keep: u16,
    pub fwd: bool,
    pub end: u16,
}

/// Extracted view of the small subset of `F2Scan` fields needed by `verdict.rs`
/// so Rust never duplicates the 100-field PG-dependent `F2Scan` struct.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2ScanVerdictView {
    pub preds: *const SiftColPred,
    pub psets: *mut CSiftPredSet,
    pub npreds: c_int,
    pub nsink_leaves: c_int,
    pub ext_recheck: bool,
    pub rowwin: *mut CSiftF2RowWin,
}

/// Evaluates all undecided scan predicates on row `r` (`sift_f2_row_verdict`).
///
/// # Safety
/// `schema`, `s`, `views`, and `decided` must be valid pointers for row `r`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_row_verdict(
    schema: *const SiftColSchema,
    s: *const c_void,
    views: *const CColView,
    decided: *const bool,
    r: c_int,
) -> u32 {
    if schema.is_null() || s.is_null() || views.is_null() || decided.is_null() {
        return V_MAYBE;
    }
    // SAFETY: non-throwing C field accessor for `F2Scan`.
    let sv = unsafe { load_verdict_view(s) };
    // SAFETY: `schema` is valid.
    let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();
    let mut all = V_YES;
    for k in 0..sv.npreds.max(0) as usize {
        // SAFETY: `k < sv.npreds` within `decided`.
        if unsafe { *decided.add(k) } {
            continue;
        }
        // SAFETY: `k < sv.npreds` within `sv.preds`.
        let pred = unsafe { sv.preds.add(k) };
        // SAFETY: `pred` is valid.
        let pr = unsafe { &*pred };
        let col = pr.col as usize;
        // SAFETY: `col` indexes `cols` and `views`; `k` indexes `sv.psets`.
        let v =
            unsafe { sift_f2_pred_row(cols.add(col), pred, sv.psets.add(k), views.add(col), r) };
        if v == V_NO {
            return V_NO;
        }
        if v == V_MAYBE && !(sv.ext_recheck && (pr.op == SIFT_COLOP_IIN || pr.exc_pass)) {
            all = V_MAYBE;
        }
    }
    all
}

unsafe fn load_verdict_view(s: *const c_void) -> CF2ScanVerdictView {
    let mut sv = CF2ScanVerdictView {
        preds: core::ptr::null(),
        psets: core::ptr::null_mut(),
        npreds: 0,
        nsink_leaves: 0,
        ext_recheck: false,
        rowwin: core::ptr::null_mut(),
    };
    // SAFETY: non-throwing C field accessor for `F2Scan`.
    unsafe { sift_f2e_pg_f2scan_verdict_view(s, &mut sv) };
    sv
}

/// Verdict for a row of an undecoded granule (`sift_f2_heap_verdict`).
///
/// # Safety
/// `s` and `decided` (`s.npreds` entries) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_heap_verdict(s: *const c_void, decided: *const bool) -> u32 {
    if s.is_null() {
        return V_MAYBE;
    }
    // SAFETY: non-throwing C field accessor for `F2Scan`.
    let sv = unsafe { load_verdict_view(s) };
    for k in 0..sv.npreds.max(0) as usize {
        // SAFETY: `k < sv.npreds` within `decided`.
        if !unsafe { *decided.add(k) } {
            return V_MAYBE;
        }
    }
    if sv.nsink_leaves == 0 { V_YES } else { V_MAYBE }
}

/// Returns whether the active bitmap has at most `SIFT_F2_HEAP_DECIDE_ROWS` rows (`sift_f2_scan_few_rows`).
///
/// # Safety
/// `active` must cover `n.div_ceil(64)` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_few_rows(active: *const u64, n: c_int) -> bool {
    if active.is_null() || n <= 0 {
        return true;
    }
    let nwords = (n as usize).div_ceil(64);
    // SAFETY: `active` holds `nwords` readable `u64` words.
    let words = unsafe { slice::from_raw_parts(active, nwords) };
    let mut rows = 0u32;
    for &w in words {
        rows = rows.saturating_add(w.count_ones());
    }
    rows <= SIFT_F2_HEAP_DECIDE_ROWS
}

fn nth_row(words: &[u64], mut k: u32) -> i32 {
    for (w, &orig) in words.iter().enumerate() {
        let mut bits = orig;
        let c = bits.count_ones();
        if k <= c {
            while k > 1 {
                bits &= bits - 1;
                k -= 1;
            }
            return ((w << 6) as i32) + (bits.trailing_zeros() as i32);
        }
        k -= c;
    }
    -1
}

/// Narrows `active` to the scan's `rowwin` slice and keeps at most `keep` rows (`sift_f2_scan_window`).
///
/// # Safety
/// `s` must be a valid `F2Scan` pointer; `active` must cover `n.div_ceil(64)` writable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_window(s: *mut c_void, active: *mut u64, n: c_int) -> u32 {
    if s.is_null() || active.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: non-throwing C field accessor for `F2Scan`.
    let sv = unsafe { load_verdict_view(s) };
    if sv.rowwin.is_null() {
        return 0;
    }
    // SAFETY: `sv.rowwin` points to `s->rowwin`.
    let w = unsafe { &mut *sv.rowwin };
    let nwords = (n as usize).div_ceil(64);
    // SAFETY: `active` holds `nwords` writable `u64` words.
    let words = unsafe { slice::from_raw_parts_mut(active, nwords) };
    let mut total = 0u32;

    w.end = if w.fwd { w.hi } else { w.lo };
    for (i, word) in words.iter_mut().enumerate() {
        let lo = i32::from(w.lo) - (i as i32) * 64;
        let hi = i32::from(w.hi) - (i as i32) * 64;
        let lo_mask = if lo <= 0 {
            u64::MAX
        } else if lo >= 64 {
            0
        } else {
            u64::MAX << (lo as u32)
        };
        let hi_mask = if hi >= 64 {
            u64::MAX
        } else if hi <= 0 {
            0
        } else {
            (1u64 << (hi as u32)) - 1
        };
        *word &= lo_mask & hi_mask;
        total += word.count_ones();
    }
    let keep = u32::from(w.keep);
    if keep == 0 || total <= keep {
        return total;
    }
    let target = if w.fwd { keep } else { total - keep + 1 };
    let cut = nth_row(words, target);
    for (i, word) in words.iter_mut().enumerate() {
        let at = cut - (i as i32) * 64;
        let m = if w.fwd {
            if at >= 63 {
                u64::MAX
            } else if at < 0 {
                0
            } else {
                (1u64 << ((at + 1) as u32)) - 1
            }
        } else if at <= 0 {
            u64::MAX
        } else if at >= 64 {
            0
        } else {
            u64::MAX << (at as u32)
        };
        *word &= m;
    }
    w.end = if w.fwd { (cut + 1) as u16 } else { cut as u16 };
    keep
}

/// Returns one past the highest set bit index in `active[0..n)` (`sift_f2_scan_rows_to`).
///
/// # Safety
/// `active` must cover `n.div_ceil(64)` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_rows_to(active: *const u64, n: c_int) -> c_int {
    if active.is_null() || n <= 0 {
        return 0;
    }
    let nwords = (n as usize).div_ceil(64);
    // SAFETY: `active` holds `nwords` readable `u64` words.
    let words = unsafe { slice::from_raw_parts(active, nwords) };
    for w in (0..nwords).rev() {
        if words[w] != 0 {
            return ((w << 6) + 64 - (words[w].leading_zeros() as usize)) as c_int;
        }
    }
    0
}
