pub(crate) use crate::leaf::ops::sift_f2e_pg_f2scan_verdict_view;
use crate::source::pred::{CColView, CSiftPredSet, V_MAYBE, V_NO, V_YES, sift_f2_pred_row};
use core::ffi::c_int;
use core::slice;
use sift_abi::col::SIFT_COL_CMP_IIN;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_table::col::api::SiftColSchema;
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
#[derive(Copy, Clone, Debug)]
pub struct CF2ScanVerdictView {
    pub preds: *const SiftColPred,
    pub psets: *mut CSiftPredSet,
    pub npreds: c_int,
    pub nsink_leaves: c_int,
    pub ext_recheck: bool,
    pub rowwin: *mut CSiftF2RowWin,
}
pub unsafe extern "C" fn sift_f2_row_verdict(
    schema: *const SiftColSchema,
    s: *const sift_abi::HostF2Scan,
    views: *const CColView,
    decided: *const bool,
    r: c_int,
) -> u32 {
    unsafe {
        if schema.is_null() || s.is_null() || views.is_null() || decided.is_null() {
            return V_MAYBE;
        }
        let sv = load_verdict_view(s);
        let cols = (*schema).cols;
        let mut all = V_YES;
        for k in 0..sv.npreds.max(0) as usize {
            if *decided.add(k) {
                continue;
            }
            let pred = sv.preds.add(k);
            let pr = &*pred;
            let col = pr.col as usize;
            let v = sift_f2_pred_row(cols.add(col), pred, sv.psets.add(k), views.add(col), r);
            if v == V_NO {
                return V_NO;
            }
            if v == V_MAYBE && !(sv.ext_recheck && (pr.op == SIFT_COL_CMP_IIN || pr.exc_pass)) {
                all = V_MAYBE;
            }
        }
        all
    }
}
unsafe fn load_verdict_view(s: *const sift_abi::HostF2Scan) -> CF2ScanVerdictView {
    let mut sv = CF2ScanVerdictView {
        preds: core::ptr::null(),
        psets: core::ptr::null_mut(),
        npreds: 0,
        nsink_leaves: 0,
        ext_recheck: false,
        rowwin: core::ptr::null_mut(),
    };
    unsafe { sift_f2e_pg_f2scan_verdict_view(s, &mut sv) };
    sv
}
pub unsafe extern "C" fn sift_f2_heap_verdict(
    s: *const sift_abi::HostF2Scan,
    decided: *const bool,
) -> u32 {
    unsafe {
        if s.is_null() {
            return V_MAYBE;
        }
        let sv = load_verdict_view(s);
        for k in 0..sv.npreds.max(0) as usize {
            if !(*decided.add(k)) {
                return V_MAYBE;
            }
        }
        if sv.nsink_leaves == 0 { V_YES } else { V_MAYBE }
    }
}
pub unsafe extern "C" fn sift_f2_scan_few_rows(active: *const u64, n: c_int) -> bool {
    if active.is_null() || n <= 0 {
        return true;
    }
    let nwords = (n as usize).div_ceil(64);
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
pub unsafe extern "C" fn sift_f2_scan_window(
    s: *mut sift_abi::HostF2Scan,
    active: *mut u64,
    n: c_int,
) -> u32 {
    unsafe {
        if s.is_null() || active.is_null() || n <= 0 {
            return 0;
        }
        let sv = load_verdict_view(s);
        if sv.rowwin.is_null() {
            return 0;
        }
        let w = &mut *sv.rowwin;
        let nwords = (n as usize).div_ceil(64);
        let words = slice::from_raw_parts_mut(active, nwords);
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
}
pub unsafe extern "C" fn sift_f2_scan_rows_to(active: *const u64, n: c_int) -> c_int {
    if active.is_null() || n <= 0 {
        return 0;
    }
    let nwords = (n as usize).div_ceil(64);
    let words = unsafe { slice::from_raw_parts(active, nwords) };
    for w in (0..nwords).rev() {
        if words[w] != 0 {
            return ((w << 6) + 64 - (words[w].leading_zeros() as usize)) as c_int;
        }
    }
    0
}
