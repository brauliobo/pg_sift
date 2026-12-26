//! Live C-ABI export for `src/agg/par/par.h` (`sift_agg_par_choose_strategy`), replacing
//! `src/agg/par/plan.c` (52 LOC).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use crate::agg::exec::abi::par::SIFT_PAR_TWO_STAGE_MAX_GROUPS;
use crate::agg::exec::consts::SIFT_RADIX_MAX_WORKERS;
const SIFT_PAR_TWO_STAGE_MERGE_RATIO: f64 = 0.05;

use crate::agg::exec::abi::par::SAGG_P_RADIX_GROUPED;
use crate::agg::exec::abi::par::SAGG_P_RADIX_UNGROUPED_DIST;
use crate::agg::exec::abi::par::SAGG_P_SERIAL;
use crate::agg::exec::abi::par::SAGG_P_TWO_STAGE;

/// Callback type for `SiftAggParInput.cost_workers`.
pub type CostWorkersFn = unsafe extern "C" fn(arg: *mut c_void, max_w: c_int) -> c_int;

/// C-ABI mirror of `SiftAggParInput` (`src/agg/par/par.h`, size 96).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggParInput {
    pub parallel_scan: bool,
    pub has_rls: bool,
    pub hazard: *const c_char,
    pub exact_float: bool,
    pub float_sum_avg: bool,
    pub has_distinct: bool,
    pub force: bool,
    pub max_workers: c_int,
    pub nkeys: c_int,
    pub nsets: c_int,
    pub _pad0: [u8; 8],
    pub est_rows: f64,
    pub granule_workers: f64,
    pub est_groups: f64,
    pub state_bytes: f64,
    pub hash_limit: f64,
    pub cost_workers: Option<CostWorkersFn>,
    pub cost_arg: *mut c_void,
}

#[inline]
const fn two_stage_cap(workers: u32) -> u32 {
    let per = 262_144u32 / workers;
    if per < SIFT_PAR_TWO_STAGE_MAX_GROUPS {
        per
    } else {
        SIFT_PAR_TWO_STAGE_MAX_GROUPS
    }
}

/// Chooses the parallel aggregation strategy (`sift_agg_par_choose_strategy`).
///
/// # Safety
/// `input`, `nworkers`, and `why` must be valid pointers.
pub unsafe fn sift_agg_par_choose_strategy(
    input: *const CSiftAggParInput,
    nworkers: *mut c_int,
    why: *mut *const c_char,
) -> u32 {
    // SAFETY: `input` is valid.
    let inp = unsafe { &*input };
    // SAFETY: initializes outputs.
    unsafe {
        *nworkers = 0;
        *why = ptr::null();
    }
    if inp.max_workers <= 0 {
        return SAGG_P_SERIAL;
    }
    let gate = if !inp.parallel_scan {
        c"sift.parallel_scan is off".as_ptr()
    } else if inp.has_rls {
        c"row security applies to its table".as_ptr()
    } else if !inp.hazard.is_null() {
        inp.hazard
    } else if inp.exact_float && inp.float_sum_avg {
        c"sift.agg_exact_float adds a float sum in the order of the rows".as_ptr()
    } else {
        ptr::null()
    };
    if !gate.is_null() {
        // SAFETY: `why` is writable.
        unsafe { *why = gate };
        return SAGG_P_SERIAL;
    }
    let workers = if inp.force {
        inp.max_workers
    } else {
        f64::from(inp.max_workers).min(inp.granule_workers) as i32
    };
    let w = if workers < 1 {
        0
    } else if inp.force {
        workers
    } else if let Some(cost_fn) = inp.cost_workers {
        // SAFETY: `cost_fn` is a pure numeric cost-model function.
        unsafe { cost_fn(inp.cost_arg, workers) }
    } else {
        0
    };
    if workers < 1 || w <= 0 {
        let msg = if workers < 1 {
            c"it reads too few granules to share with workers".as_ptr()
        } else {
            c"the cost model expects the workers to take longer than one process".as_ptr()
        };
        // SAFETY: `why` is writable.
        unsafe { *why = msg };
        return SAGG_P_SERIAL;
    }
    let nw = w.min(workers).min((SIFT_RADIX_MAX_WORKERS - 1) as i32);
    // SAFETY: `nworkers` is writable.
    unsafe { *nworkers = nw };
    if inp.has_distinct {
        return if inp.nkeys == 0 && inp.nsets == 0 {
            SAGG_P_RADIX_UNGROUPED_DIST
        } else {
            SAGG_P_RADIX_GROUPED
        };
    }
    let ring_bytes = inp.est_groups * f64::from(nw) * inp.state_bytes;
    if inp.est_groups <= f64::from(two_stage_cap(nw as u32))
        && inp.est_groups * f64::from(nw) <= inp.est_rows * SIFT_PAR_TWO_STAGE_MERGE_RATIO
        && ring_bytes <= inp.hash_limit * 0.5
    {
        return SAGG_P_TWO_STAGE;
    }
    SAGG_P_RADIX_GROUPED
}

const _: () = {
    assert!(size_of::<CSiftAggParInput>() == 96);
    assert!(offset_of!(CSiftAggParInput, est_rows) == 40);
    assert!(offset_of!(CSiftAggParInput, cost_workers) == 80);
};
