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
crate::scan::pg_safe_fns! {
    pub sift_f2_row_verdict(schema: &SiftColSchema, s: &sift_abi::HostF2Scan, views: &[CColView], decided: &[bool], r: c_int,) -> Result<u32, sift_host::SiftError> => {
    Ok({
        let state = ScanState::of(s);
        let cols = schema.cols();
        let mut all = V_YES;
        let preds = sift_pg_base::guard::opt_slice(state.preds.get(), state.npred.get().max(0) as usize);
        for (k, pr) in preds.iter().enumerate() {
            if decided[k] {
                continue;
            }
            let col = pr.col as usize;
            let pset = sift_pg_base::guard::opt_slice(state.psets.get().cast::<CSiftPredSet>(), k + 1)
                .get(k)
                .map_or(core::ptr::null_mut(), |p| core::ptr::from_ref(p).cast_mut());
            let v = sift_f2_pred_row(&cols[col], pr, pset, &views[col], r)?;
            if v == V_NO {
                return Ok(V_NO);
            }
            if v == V_MAYBE && !(state.ext_recheck.get() && (pr.op == SIFT_COL_CMP_IIN || pr.exc_pass)) {
                all = V_MAYBE;
            }
        }
        all
    })
    };
}
pub fn sift_f2_scan_window(s: &sift_abi::HostF2Scan, rows: &mut [u64]) -> u32 {
    if rows.is_empty() {
        return 0;
    }
    let window = { &ScanState::of(s).rowwin };
    let CSiftF2RowWin { lo, hi, keep, fwd, .. } = window.get();
    let cut = RowWindow { lo, hi, keep, forward: fwd }.narrow(rows);
    window.set(CSiftF2RowWin { end: cut.end, ..window.get() });
    cut.rows
}
