//! Thin C-ABI FFI bridge for `src/agg/join/series.h`, backed by
//! `#![forbid(unsafe_code)]` `sift_planner::join_exec`.

use core::ptr;
use sift_abi::pg::INT4OID;

use sift_planner::agg2_core::series_bounds;
pub use sift_planner::join_exec::CSiftSeriesCursor;
use sift_planner::join_exec::series_expand;

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_I32};

use super::{c_slice, c_slice_mut};

/// C-ABI mirror of `SiftSeriesIn` (`src/agg/join/series.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSeriesIn {
    pub lo: *const CSiftVec,
    pub hi: *const CSiftVec,
    pub active: *const u64,
    pub n: u16,
    pub step: i64,
    pub min: i64,
    pub max: i64,
    pub left: bool,
}

/// Constructs a `SiftSeriesIn` for `type` (`INT4OID` or `INT8OID`) (`sift_series_in`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_series_in(typid: u32, step: i64, left: bool) -> CSiftSeriesIn {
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

/// Reads an integer bound at row `r`, returning `None` if NULL.
///
/// # Safety
/// `v` must be valid for row `r`.
#[inline]
unsafe fn value_at(v: *const CSiftVec, r: u32) -> Option<i64> {
    // SAFETY: caller guarantees `v` is valid for row `r`.
    unsafe {
        let vec = &*v;
        if !vec.valid_at(r as usize) {
            return None;
        }
        Some(if vec.r#type == SVEC_I32 {
            i64::from(*vec.data.cast::<i32>().add(r as usize))
        } else {
            *vec.data.cast::<i64>().add(r as usize)
        })
    }
}

/// Expands at most `cap` lateral `generate_series` pairs (`sift_series_expand`).
///
/// # Safety
/// `input`, `cur`, `row`, `val`, and `valid` must be valid pointers for their lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_series_expand(
    input: *const CSiftSeriesIn,
    cur: *mut CSiftSeriesCursor,
    row: *mut u32,
    val: *mut i64,
    valid: *mut u64,
    cap: u32,
) -> u32 {
    // SAFETY: caller guarantees `input`, `cur`, and output buffers are valid.
    let (inp, c) = unsafe { (&*input, &mut *cur) };
    let n = u32::from(inp.n);
    let awords = n.div_ceil(64) as usize;
    let vwords = cap.div_ceil(64) as usize;
    // SAFETY: slice lengths match `n` and `cap`.
    let (active_s, row_s, val_s, valid_s) = unsafe {
        (
            c_slice(inp.active, awords),
            c_slice_mut(row, cap as usize),
            c_slice_mut(val, cap as usize),
            c_slice_mut(valid, vwords),
        )
    };
    series_expand(
        n,
        inp.step,
        inp.min,
        inp.max,
        inp.left,
        active_s,
        |r| {
            // SAFETY: `r < inp.n`, so `inp.lo` and `inp.hi` are valid at row `r`.
            unsafe { (value_at(inp.lo, r), value_at(inp.hi, r)) }
        },
        c,
        row_s,
        val_s,
        valid_s,
    )
}
