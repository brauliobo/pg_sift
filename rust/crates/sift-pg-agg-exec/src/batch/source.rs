use crate::abi::agg::CSiftAggVexpr;
use crate::consts::{TIMESTAMPOID, TIMESTAMPTZOID};
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::win::carry::CSiftAggBatch;
use core::ffi::c_void;
pub unsafe fn sift_rs_agg_vexpr_ts_bounds(
    quals_raw: *const CSiftAggVexpr,
    in_raw: *const CSiftAggInput,
    b_raw: *const CSiftAggBatch,
    zone_out: *mut *mut c_void,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    unsafe {
        let (quals, inp, b) = (
            &*quals_raw.cast::<CSiftAggVexpr>(),
            &*in_raw.cast::<CSiftAggInput>(),
            &*b_raw,
        );
        let zone = quals.zone;
        if zone.is_null() {
            return false;
        }
        let (ncols, n) = (inp.ncols as usize, usize::from(b.n));
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for i in 0..ncols {
            let typid = inp.col[i].typid;
            if typid != TIMESTAMPTZOID && typid != TIMESTAMPOID {
                continue;
            }
            let v = &*b.col.add(i);
            let data = v.data.cast::<i64>();
            for r in 0..n {
                let valid = if v.all_valid {
                    true
                } else {
                    (((*v.valid.add(r >> 6)) >> (r & 63)) & 1) != 0
                };
                if valid {
                    let x = *data.add(r);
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
            *zone_out = zone;
            *lo_out = lo;
            *hi_out = hi;
            true
        } else {
            false
        }
    }
}
