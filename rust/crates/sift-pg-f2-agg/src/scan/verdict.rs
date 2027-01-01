pub(crate) use crate::leaf::ops::sift_f2e_pg_f2scan_verdict_view;
use crate::source::pred::{CColView, CSiftPredSet, V_MAYBE, V_NO, V_YES, sift_f2_pred_row};
use core::ffi::c_int;
use sift_abi::col::SIFT_COL_CMP_IIN;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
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
#[derive(Copy, Clone, Debug)]
pub struct CF2ScanVerdictView {
    pub preds: *const SiftColPred,
    pub psets: *mut CSiftPredSet,
    pub npreds: c_int,
    pub nsink_leaves: c_int,
    pub ext_recheck: bool,
    pub rowwin: *mut CSiftF2RowWin,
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
        let sv = load_verdict_view(s);
        let cols = (*schema).cols_ptr();
        let mut all = V_YES;
        for k in 0..sv.npreds.max(0) as usize {
            if *decided.add(k) {
                continue;
            }
            let pred = sv.preds.add(k);
            let pr = &*pred;
            let col = pr.col as usize;
            let v = sift_f2_pred_row(cols.add(col), pred, sv.psets.add(k), views.add(col), r)?;
            if v == V_NO {
                return Ok(V_NO);
            }
            if v == V_MAYBE && !(sv.ext_recheck && (pr.op == SIFT_COL_CMP_IIN || pr.exc_pass)) {
                all = V_MAYBE;
            }
        }
        all
    })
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
pub unsafe fn sift_f2_heap_verdict(s: *const sift_abi::HostF2Scan, decided: *const bool) -> u32 {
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
pub unsafe fn sift_f2_scan_window(s: *mut sift_abi::HostF2Scan, active: *mut u64, n: c_int) -> u32 {
    if s.is_null() || active.is_null() || n <= 0 {
        return 0;
    }
    let (window, rows) = unsafe {
        let Some(window) = load_verdict_view(s).rowwin.as_mut() else {
            return 0;
        };
        (window, sift_pg_base::guard::opt_slice_mut(active, (n as usize).div_ceil(64)))
    };
    let CSiftF2RowWin { lo, hi, keep, fwd, .. } = *window;
    let cut = RowWindow { lo, hi, keep, forward: fwd }.narrow(rows);
    window.end = cut.end;
    cut.rows
}
