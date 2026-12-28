use crate::guard::run_ffi;
use crate::plan::common::{c_slice, write_opt};
use core::ffi::{CStr, c_char};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::card_est_test::{CardEstTestResult, EvalCardEstTestArgs, eval_card_est_test};
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRsCardTestOut {
    pub est_rows: f64,
    pub selectivity: f64,
    pub g_eff: f64,
    pub g_total: f64,
    pub confidence: f64,
    pub exact_zero: bool,
    pub used_scope_l2: bool,
    pub ndv_c1: f64,
}
impl From<CardEstTestResult> for SiftRsCardTestOut {
    fn from(r: CardEstTestResult) -> Self {
        Self {
            est_rows: r.est_rows,
            selectivity: r.selectivity,
            g_eff: r.g_eff,
            g_total: r.g_total,
            confidence: r.confidence,
            exact_zero: r.exact_zero,
            used_scope_l2: r.used_scope_l2,
            ndv_c1: r.ndv_c1,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_card_est(
    nrows: u32,
    c0: *const i64,
    n0: *const bool,
    c1: *const i64,
    n1: *const bool,
    c2: *const i64,
    n2: *const bool,
    doc_null: *const bool,
    present: *const bool,
    pred_text: *const c_char,
    granule_rows: i32,
    granules_per_part: i32,
    sample_want: i32,
    out: *mut SiftRsCardTestOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let n = nrows as usize;
            let cols = [c_slice(c0, n), c_slice(c1, n), c_slice(c2, n)];
            let nulls = [c_slice(n0, n), c_slice(n1, n), c_slice(n2, n)];
            let (dn, pr) = (c_slice(doc_null, n), c_slice(present, n));
            let text = if pred_text.is_null() {
                ""
            } else {
                CStr::from_ptr(pred_text).to_str().unwrap_or("")
            };
            let res = eval_card_est_test(EvalCardEstTestArgs {
                cols,
                nulls,
                doc_null: dn,
                present: pr,
                pred_text: text,
                granule_rows,
                granules_per_part,
                sample_want,
            })
            .map_err(|msg| SiftError::invalid(msg))?;
            write_opt(out, SiftRsCardTestOut::from(res));
            Ok(())
        })
    }
}
