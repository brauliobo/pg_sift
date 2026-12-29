use crate::plan::common::{c_slice, c_slice_mut};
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
    CSiftSeriesIn {
        lo: ptr::null(),
        hi: ptr::null(),
        active: ptr::null(),
        n: 0,
        step,
        min,
        max,
        left,
    }
}
#[inline]
unsafe fn value_at(v: *const CSiftVec, r: u32) -> Option<i64> {
    unsafe {
        let vec = &*v;
        if !vec.valid_at(r as usize) {
            return None;
        }
        Some(if vec.r#type == SVEC_I32 {
            i64::from(core::ptr::read_unaligned(
                vec.data.cast::<i32>().add(r as usize),
            ))
        } else {
            core::ptr::read_unaligned(vec.data.cast::<i64>().add(r as usize))
        })
    }
}
pub unsafe fn sift_series_expand(
    input: *const CSiftSeriesIn,
    cur: *mut CSiftSeriesCursor,
    row: *mut u32,
    val: *mut i64,
    valid: *mut u64,
    cap: u32,
) -> u32 {
    unsafe {
        let (inp, c) = (&*input, &mut *cur);
        let n = u32::from(inp.n);
        let awords = n.div_ceil(64) as usize;
        let vwords = cap.div_ceil(64) as usize;
        let (active_s, row_s, val_s, valid_s) = (
            c_slice(inp.active, awords),
            c_slice_mut(row, cap as usize),
            c_slice_mut(val, cap as usize),
            c_slice_mut(valid, vwords),
        );
        series_expand(
            n,
            inp.step,
            inp.min,
            inp.max,
            inp.left,
            active_s,
            |r| (value_at(inp.lo, r), value_at(inp.hi, r)),
            c,
            row_s,
            val_s,
            valid_s,
        )
    }
}
