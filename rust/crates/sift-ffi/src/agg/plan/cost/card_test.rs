//! Testing-only FFI entrypoint for `sift._test_card_est`.

use core::ffi::{CStr, c_char};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::card_est_test::{CardEstTestResult, eval_card_est_test};
use sift_host::SiftError;

use crate::agg::plan::common::c_slice;
use crate::agg::plan::common::write_opt;
use crate::guard::run_ffi;

/// C-ABI return payload for `sift_rs_test_card_est`.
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

/// Evaluates `sift._test_card_est` over raw column arrays extracted by PG.
///
/// # Safety
/// Every non-null slice pointer must be valid for `nrows` elements, `pred_text`
/// must be a valid NUL-terminated UTF-8 string, and `out`/`err` must be valid
/// writable pointers (or null).
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: caller upholds `err` contract for `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let n = nrows as usize;
            // SAFETY: caller guarantees each column/null slice is valid for `n` items.
            let cols = [c_slice(c0, n), c_slice(c1, n), c_slice(c2, n)];
            // SAFETY: caller guarantees each null slice is valid for `n` items.
            let nulls = [c_slice(n0, n), c_slice(n1, n), c_slice(n2, n)];
            // SAFETY: caller guarantees `doc_null` and `present` are valid for `n` items.
            let (dn, pr) = (c_slice(doc_null, n), c_slice(present, n));
            // SAFETY: caller guarantees `pred_text` is null or a valid NUL-terminated string.
            let text = if pred_text.is_null() {
                ""
            } else {
                CStr::from_ptr(pred_text).to_str().unwrap_or("")
            };
            let res = eval_card_est_test(
                cols,
                nulls,
                dn,
                pr,
                text,
                granule_rows,
                granules_per_part,
                sample_want,
            )
            .map_err(|msg| SiftError::InvalidParam { msg })?;
            // SAFETY: caller guarantees `out` is null or writable.
            write_opt(out, SiftRsCardTestOut::from(res));
            Ok(())
        })
    }
}
