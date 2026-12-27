//! Live C-ABI exports for `src/agg/batch_source.h`, replacing `src/agg/batch_source.c` (45 LOC).

use crate::abi::agg::CSiftAggVexpr;
use crate::consts::{TIMESTAMPOID, TIMESTAMPTZOID};
use crate::shared::plan_expr_lower::CSiftAggInput;
use crate::win::carry::CSiftAggBatch;
use core::ffi::c_void;

/// Computes the `[lo, hi]` timestamp range of a batch for `zone_cover`
/// (`sift_rs_agg_vexpr_ts_bounds`). Returns `true` when `quals->zone != NULL` and `lo <= hi`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_agg_vexpr_ts_bounds(
    quals_raw: *const c_void,
    in_raw: *const c_void,
    b_raw: *const CSiftAggBatch,
    zone_out: *mut *mut c_void,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    // SAFETY: caller guarantees `quals_raw`, `in_raw`, and `b_raw` are valid.
    let (quals, inp, b) = unsafe {
        (
            &*quals_raw.cast::<CSiftAggVexpr>(),
            &*in_raw.cast::<CSiftAggInput>(),
            &*b_raw,
        )
    };
    let zone = quals.zone;
    if zone.is_null() {
        return false;
    }
    let ncols = inp.ncols as usize;
    let n = usize::from(b.n);
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for i in 0..ncols {
        let typid = inp.col[i].typid;
        if typid != TIMESTAMPTZOID && typid != TIMESTAMPOID {
            continue;
        }
        // SAFETY: `b.col` covers `i`.
        let v = unsafe { &*b.col.add(i) };
        let data = v.data.cast::<i64>();
        for r in 0..n {
            // SAFETY: checks validity bitmap (`v.valid` non-null when `!v.all_valid`).
            let valid = if v.all_valid {
                true
            } else {
                // SAFETY: `v.valid` covers word `r >> 6`.
                ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
            };
            if valid {
                // SAFETY: `data` covers `r`.
                let x = unsafe { *data.add(r) };
                if x < lo {
                    lo = x;
                }
                if x > hi {
                    hi = x;
                }
            }
        }
    }
    if lo <= hi {
        // SAFETY: outputs are writable.
        unsafe {
            *zone_out = zone;
            *lo_out = lo;
            *hi_out = hi;
        }
        true
    } else {
        false
    }
}
