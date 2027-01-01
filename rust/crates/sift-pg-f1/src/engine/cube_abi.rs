use crate::abi::src::SiftVecC;
use crate::abi::ws::SiftF1RelC;
use crate::abi::ws::SiftSrcUnitC;
use crate::abi::ws::{SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
pub(super) const CUBE_KEYS: usize = 2;
pub(super) use crate::consts::{SIFT_SRC_MAX_MEAS, SIFT_SRC_MAX_RDIMS};
/// C-ABI mirror of `SiftF1UnitSink` (`src/col/f1/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1UnitSinkC {
    pub offer: Option<UnitOffer>,
    pub arg: *mut c_void,
}
pub use crate::abi::ws::{SiftSrcPresenceC, SiftSrcRollupNeedC};
/// A callback that offers a unit to a sink.
pub type UnitOffer =
    unsafe extern "C" fn(arg: *mut c_void, rd: *const c_void, src: *mut c_void, unit: *const SiftSrcUnitC) -> bool;
pub(super) fn register_box<T>(cx: Option<&HostMemCtx>, val: T) -> Result<*mut T, SiftError> {
    // SAFETY: Caller passes a valid Postgres `HostMemCtx` (or null for current context).
    unsafe { crate::pg::mcxt::pg_own_box(cx.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), val).map(|(p, _)| p) }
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
pub(crate) fn with_f1_rel<T>(
    relid: u32,
    is_table: bool,
    body: impl FnOnce(&sift_abi::HostRel) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let mut rel = SiftF1RelC { rel: ptr::null_mut(), heap: ptr::null_mut() };
        let mut request = pg_leaf!(crate::abi::pg_req::ParallelPlanner; i32s_0: 1, i32s_1: 2, p0: ptr::from_mut(&mut rel), b0: true, u32s_0: relid, b1: is_table);
        sift_pg_base::host_result!(request.call())?;
        let res = body(&*rel.rel);
        request.b0 = false;
        let _ = sift_pg_base::host_result!(request.call());
        res
    }
}
