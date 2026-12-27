//! Helper sinks and pre-aggregate helpers for Format 1 cube orchestration (`RollupState`,
//! `KtabState`, `DictCountState`, `ZoneTests`, distinct merges, and PG reader leaf bindings).

use crate::abi::ws::SiftF1RelC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::abi::src::SiftVecC;
use crate::abi::ws::SiftSrcUnitC;
use crate::col::pg_prim::sift_cpg_mcxt_register_drop;
use crate::engine::preagg_orch::{
    CubeAggFlatC, SiftF1PredC, SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC,
};
pub(super) const CUBE_KEYS: usize = 2;
pub(super) use crate::consts::{SF1P_NULL, SIFT_SRC_MAX_MEAS, SIFT_SRC_MAX_RDIMS};

/// C-ABI mirror of `SiftF1UnitSink` (`src/col/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1UnitSinkC {
    pub offer: Option<
        unsafe extern "C" fn(
            arg: *mut c_void,
            rd: *const c_void,
            src: *mut c_void,
            unit: *const SiftSrcUnitC,
        ) -> bool,
    >,
    pub arg: *mut c_void,
}

pub use crate::abi::ws::SiftSrcRollupNeedC;

pub use crate::abi::ws::SiftSrcPresenceC;

/// Flat descriptor populated by PG AST extraction in `f1_pg_eng_preagg_a.c` for `CubeState`.
#[derive(Debug)]
pub struct CubeBindInC {
    pub group: *mut c_void,
    pub stats: *mut c_void,
    pub cal_key: *mut c_void,
    pub nkeys: c_int,
    pub key_leaf: [c_int; CUBE_KEYS],
    pub key_text: [bool; CUBE_KEYS],
    pub filtered: bool,
    pub one_dist: bool,
    pub dist_leaf: c_int,
    pub dist_agg: c_int,
    pub naggs: c_int,
    pub aggs: *const CubeAggFlatC,
    pub agg_text: *const bool,
    pub npred: c_int,
    pub nprune: c_int,
    pub preds: *const SiftF1PredC,
    pub hist_text: bool,
    pub hist_typid: u32,
    pub offer_tramp:
        unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const SiftSrcUnitC) -> bool,
}

/// Flat descriptor populated by PG AST extraction for `DictCountState`.
#[repr(C)]
#[derive(Debug)]
pub struct DcBindInC {
    pub group: *mut c_void,
    pub stats: *mut c_void,
    pub leaf: c_int,
    pub op: c_int,
    pub val_ptr: *const u8,
    pub val_len: u32,
    pub offer_tramp:
        unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *const SiftSrcUnitC) -> bool,
}

pub(super) use crate::engine::pg::cal_key::sift_cpg_f1_cal_key_fits;
pub(super) use crate::engine::pg::cal_key::sift_cpg_f1_cal_key_put;
pub(super) use crate::engine::pg::cal_key::sift_cpg_f1_cal_key_vec;
pub(super) use crate::engine::pg::cal_key::sift_f1_pred_cbs_ptr;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_agg_merge_cells;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_agg_merge_dist;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_agg_sketch_acc;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_agg_takes_cells;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_cube_extract;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_dc_extract;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_leaf_typid_text;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_pre_stats_ratio;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_preagg_rollups;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_sink_offer;
pub(super) use crate::engine::pg::cube::sift_cpg_f1_stats_add;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_seg_count;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_seg_hist;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_agg;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_except;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_hist;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_hll;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_keeps_except;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_presence;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_rollup;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_rows;
pub(super) use crate::engine::pg::cube::sift_cpg_f1rd_unit_seg;

unsafe extern "C" fn drop_boxed<T>(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created by `Box::into_raw` for `T` and registered once.
        drop(unsafe { Box::from_raw(p.cast::<T>()) });
    }
}

pub(super) fn register_box<T>(cx: *mut HostMemCtx, val: T) -> Result<*mut T, SiftError> {
    let raw = Box::into_raw(Box::new(val));
    if let Err(e) = unsafe {
        sift_pg_base::host_result!(sift_cpg_mcxt_register_drop(
            cx,
            raw.cast(),
            drop_boxed::<T>,
            ptr::null_mut()
        ))
    } {
        drop(unsafe { Box::from_raw(raw) });
        return Err(e);
    }
    Ok(raw)
}

pub(super) fn copy_slice<T: Copy>(ptr: *const T, n: usize) -> Vec<T> {
    if n > 0 && !ptr.is_null() {
        unsafe { core::slice::from_raw_parts(ptr, n) }.to_vec()
    } else {
        Vec::new()
    }
}

pub(super) unsafe extern "C" fn dummy_offer(
    _: *mut c_void,
    _: *const c_void,
    _: *mut c_void,
    _: *const SiftSrcUnitC,
) -> bool {
    false
}

pub(super) fn zero_vec() -> SiftVecC {
    SiftVecC {
        data: ptr::null_mut(),
        valid: ptr::null_mut(),
        sel: ptr::null_mut(),
        len: 0,
        all_valid: false,
        dense: false,
        r#type: 0,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    }
}

pub(super) fn zero_hist() -> SiftSrcHistC {
    SiftSrcHistC {
        ngroups: 0,
        has_null: false,
        key: ptr::null(),
        dict: ptr::null(),
        count: ptr::null(),
        nmeas: 0,
        meas: [0; SIFT_SRC_MAX_MEAS],
        nn: [ptr::null(); SIFT_SRC_MAX_MEAS],
        sum: [ptr::null(); SIFT_SRC_MAX_MEAS],
        sumf: [ptr::null(); SIFT_SRC_MAX_MEAS],
        min: [ptr::null(); SIFT_SRC_MAX_MEAS],
        max: [ptr::null(); SIFT_SRC_MAX_MEAS],
        grain: 0,
    }
}

pub(super) fn zero_rollup() -> SiftSrcRollupC {
    SiftSrcRollupC {
        ntuples: 0,
        ndims: 0,
        dim: [0; SIFT_SRC_MAX_RDIMS],
        key: [ptr::null(); SIFT_SRC_MAX_RDIMS],
        isnull: [ptr::null(); SIFT_SRC_MAX_RDIMS],
        dict: [ptr::null(); SIFT_SRC_MAX_RDIMS],
        count: ptr::null(),
        nmeas: 0,
        meas: [0; SIFT_SRC_MAX_MEAS],
        nn: [ptr::null(); SIFT_SRC_MAX_MEAS],
        sum: [ptr::null(); SIFT_SRC_MAX_MEAS],
        sumf: [ptr::null(); SIFT_SRC_MAX_MEAS],
        min: [ptr::null(); SIFT_SRC_MAX_MEAS],
        max: [ptr::null(); SIFT_SRC_MAX_MEAS],
        minf: [ptr::null(); SIFT_SRC_MAX_MEAS],
        maxf: [ptr::null(); SIFT_SRC_MAX_MEAS],
    }
}

pub(super) fn zero_unit_agg() -> SiftSrcUnitAggC {
    SiftSrcUnitAggC {
        nvals: 0,
        nnull: 0,
        has_minmax: false,
        min: 0,
        max: 0,
        min_f: 0.0,
        max_f: 0.0,
        has_sums: false,
        sum: [0; 2],
        sumsq: [0; 2],
        sum_f: 0.0,
        has_nan: false,
        overflow: false,
        is_const: false,
        loose: false,
    }
}

/// Runs `body` on the opened index or table of `relid` and closes it, whatever `body` returns.
pub(crate) fn with_f1_rel<T>(
    relid: u32,
    is_table: bool,
    body: impl FnOnce(&SiftF1RelC) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut rel = SiftF1RelC {
        rel: ptr::null_mut(),
        heap: ptr::null_mut(),
    };
    let mut request = pg_leaf!(crate::abi::pg_req::ParallelPlanner; i32s_0: 1, i32s_1: 2, p0: ptr::from_mut(&mut rel), b0: true, u32s_0: relid, b1: is_table);
    unsafe { sift_pg_base::host_result!(request.call()) }?;
    let res = body(&rel);
    // SAFETY: closes what was opened above.
    request.b0 = false;
    let _ = unsafe { sift_pg_base::host_result!(request.call()) };
    res
}
