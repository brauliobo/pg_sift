use crate::scan::layout::ScanState;
use crate::source::pred::{CColView, CSiftPredSet, V_MAYBE, V_NO, V_YES, sift_f2_pred_row};
use core::ffi::c_int;
use sift_abi::col::SIFT_COL_CMP_IIN;
use sift_pg_table::col::api::SiftColSchema;
use sift_vec::rows::RowWindow;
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
pub unsafe fn sift_f2_row_verdict(
    schema: *const SiftColSchema,
    s: *const sift_abi::HostF2Scan,
    views: *const CColView,
    decided: *const bool,
    r: c_int,
) -> Result<u32, sift_host::SiftError> {
    Ok(unsafe {
        if schema.is_null() || s.is_null() || views.is_null() || decided.is_null() {
            return Ok(V_MAYBE);
        }
        let state = ScanState::of(s);
        let cols = (*schema).cols_ptr();
        let mut all = V_YES;
        for k in 0..state.npred.get().max(0) as usize {
            if *decided.add(k) {
                continue;
            }
            let pred = state.preds.get().add(k);
            let pr = &*pred;
            let col = pr.col as usize;
            let v = sift_f2_pred_row(
                cols.add(col),
                pred,
                state.psets.get().cast::<CSiftPredSet>().add(k),
                views.add(col),
                r,
            )?;
            if v == V_NO {
                return Ok(V_NO);
            }
            if v == V_MAYBE && !(state.ext_recheck.get() && (pr.op == SIFT_COL_CMP_IIN || pr.exc_pass)) {
                all = V_MAYBE;
            }
        }
        all
    })
}
pub unsafe fn sift_f2_heap_verdict(s: *const sift_abi::HostF2Scan, decided: *const bool) -> u32 {
    unsafe {
        if s.is_null() {
            return V_MAYBE;
        }
        let state = ScanState::of(s);
        for k in 0..state.npred.get().max(0) as usize {
            if !(*decided.add(k)) {
                return V_MAYBE;
            }
        }
        if state.sink_leaves.get().is_null() || state.nsink_leaves.get() == 0 { V_YES } else { V_MAYBE }
    }
}
pub unsafe fn sift_f2_scan_window(s: *mut sift_abi::HostF2Scan, active: *mut u64, n: c_int) -> u32 {
    if s.is_null() || active.is_null() || n <= 0 {
        return 0;
    }
    let (window, rows) =
        unsafe { (&ScanState::of(s).rowwin, sift_pg_base::guard::opt_slice_mut(active, (n as usize).div_ceil(64))) };
    let CSiftF2RowWin { lo, hi, keep, fwd, .. } = window.get();
    let cut = RowWindow { lo, hi, keep, forward: fwd }.narrow(rows);
    window.set(CSiftF2RowWin { end: cut.end, ..window.get() });
    cut.rows
}
