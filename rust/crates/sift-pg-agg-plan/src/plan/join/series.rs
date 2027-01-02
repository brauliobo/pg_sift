use crate::plan::common::c_slice;
use core::ptr;
use sift_abi::agg::SVEC_I32;
use sift_abi::pg::INT4OID;
use sift_pg_agg_abi::vector::CSiftVec;
pub use sift_pg_agg_exec::shared::plan::join_series::CSiftSeriesIn;
use sift_planner::agg2::series_bounds;
pub use sift_planner::join::exec::CSiftSeriesCursor;
use sift_planner::join::exec::series_expand;
pub fn sift_series_in(typid: u32, step: i64, left: bool) -> CSiftSeriesIn {
    let (min, max) = series_bounds(typid == INT4OID);
    CSiftSeriesIn { lo: ptr::null(), hi: ptr::null(), active: ptr::null(), n: 0, step, min, max, left }
}
#[inline]
fn value_at(vec: &CSiftVec, r: u32) -> Option<i64> {
    unsafe {
        if !vec.valid_at(r as usize) {
            return None;
        }
        Some(if vec.ty() == SVEC_I32 {
            i64::from(sift_pg_base::guard::opt_slice(vec.data_mut_ptr().cast::<i32>(), r as usize + 1)[r as usize])
        } else {
            sift_pg_base::guard::opt_slice(vec.data_mut_ptr().cast::<i64>(), r as usize + 1)[r as usize]
        })
    }
}
pub fn sift_series_expand(
    inp: &CSiftSeriesIn,
    c: &mut CSiftSeriesCursor,
    row_s: &mut [u32],
    val_s: &mut [i64],
    valid_s: &mut [u64],
) -> u32 {
    unsafe {
        let (lo, hi) = (&*inp.lo, &*inp.hi);
        let n = u32::from(inp.n);
        let awords = n.div_ceil(64) as usize;
        let active_s = c_slice(inp.active, awords);
        series_expand(
            n,
            inp.step,
            inp.min,
            inp.max,
            inp.left,
            active_s,
            |r| (value_at(lo, r), value_at(hi, r)),
            c,
            row_s,
            val_s,
            valid_s,
        )
    }
}
