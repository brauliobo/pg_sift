//! Helper sinks and pre-aggregate helpers for Format 1 cube orchestration (`RollupState`,
//! `KtabState`, `DictCountState`, `ZoneTests`, distinct merges, and PG reader leaf bindings).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_register_drop;
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::{
    AggAccC, CubeAggFlatC, PredHostCbs, SiftF1PredC, SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC,
};
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::SiftRollupCoverDescC;
use crate::r3_f1_ws_ffi::abi::SiftSrcUnitC;
use crate::r3_f1_ws_ffi::abi_src::SiftVecC;

pub(super) const CUBE_KEYS: usize = 2;
pub(super) const SIFT_SRC_MAX_MEAS: usize = 8;
pub(super) const SIFT_SRC_MAX_RDIMS: usize = 6;
pub(super) const SF1P_NULL: c_int = 0;

/// C-ABI mirror of `SiftF1UnitSink` (`src/col/f1/store_ops.h`).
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

/// One measure requirement entry.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct RollupNeedMeasC {
    pub leaf: c_int,
    pub sums: bool,
    pub minmax: bool,
    pub _pad: [u8; 2],
}

/// C-ABI mirror of `SiftSrcRollupNeed` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcRollupNeedC {
    pub all: bool,
    pub _pad0: [u8; 3],
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS + SIFT_SRC_MAX_MEAS],
    pub nmeas: c_int,
    pub meas: [RollupNeedMeasC; SIFT_SRC_MAX_MEAS],
}

/// C-ABI mirror of `SiftSrcPresence` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcPresenceC {
    pub wbase: i64,
    pub nwords: u64,
    pub words: *const u8,
    pub nkeys: u32,
    pub _pad: u32,
    pub keys: *const i64,
}

/// Flat descriptor populated by PG AST extraction in `f1_pg_eng_preagg_a.c` for `CubeState`.
#[repr(C)]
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

unsafe extern "C" {
    pub(super) fn sift_f1_pred_cbs_ptr() -> *const PredHostCbs;
    pub(super) fn sift_cpg_f1_cal_key_fits(ck: *const c_void, h: *const SiftSrcHistC) -> bool;
    pub(super) fn sift_cpg_f1_cal_key_put(
        ck: *mut c_void,
        h: *const SiftSrcHistC,
        r: u32,
        row: c_int,
    );
    pub(super) fn sift_cpg_f1_cal_key_vec(
        ck: *mut c_void,
        n: c_int,
        out: *mut *mut SiftVecC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_agg_takes_cells(g: *mut c_void) -> bool;
    pub(super) fn sift_cpg_f1_agg_merge_cells(
        g: *mut c_void,
        keys: *const *mut SiftVecC,
        acc: *const AggAccC,
        n: u16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_agg_merge_dist(
        g: *mut c_void,
        agg: c_int,
        v: *mut SiftVecC,
        n: u16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_agg_sketch_acc(
        blob: *const u8,
        ucx: *mut HostMemCtx,
        out: *mut AggAccC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_stats_add(
        stats: *mut c_void,
        pruned_zone: u64,
        preagg: u64,
        preagg_super: u64,
        preagg_delta: u64,
        preagg_net: u64,
        except_read: u64,
    );
    pub(super) fn sift_cpg_f1rd_unit_rows(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        out: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_agg(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        z: *mut SiftSrcUnitAggC,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_hist(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        dim: c_int,
        need: *const SiftSrcRollupNeedC,
        h: *mut SiftSrcHistC,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_rollup(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        list: c_int,
        need: *const SiftSrcRollupNeedC,
        r: *mut SiftSrcRollupC,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_presence(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        p: *mut SiftSrcPresenceC,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_hll(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        blob_out: *mut *const u8,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_except(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_keeps_except(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_unit_seg(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
    ) -> *const c_void;
    pub(super) fn sift_cpg_f1rd_seg_hist(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        h: *mut SiftSrcHistC,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1rd_seg_count(
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        leaf: c_int,
        op: c_int,
        val_ptr: *const u8,
        val_len: u32,
        rows_out: *mut u64,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_sink_offer(
        sink: *const SiftF1UnitSinkC,
        rd: *const c_void,
        src: *mut c_void,
        unit: *const SiftSrcUnitC,
        out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_cube_extract(
        a: *const c_void,
        scan: *const c_void,
        cx: *mut HostMemCtx,
        out: *mut CubeBindInC,
        ok_out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_dc_extract(
        a: *const c_void,
        scan: *const c_void,
        cx: *mut HostMemCtx,
        out: *mut DcBindInC,
        ok_out: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_pre_stats_ratio(
        index: *mut c_void,
        ratio_out: *mut f64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_cpg_f1_leaf_typid_text(
        a: *const c_void,
        leaf: c_int,
        typid_out: *mut u32,
        is_text_out: *mut bool,
    );
    pub(super) fn sift_cpg_f1_preagg_rollups(
        pa: *const c_void,
        rds_out: *mut SiftRollupCoverDescC,
        n_out: *mut c_int,
    );
}

unsafe extern "C" fn drop_boxed<T>(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created by `Box::into_raw` for `T` and registered once.
        drop(unsafe { Box::from_raw(p.cast::<T>()) });
    }
}

pub(super) fn register_box<T>(cx: *mut HostMemCtx, val: T) -> Result<*mut T, SiftError> {
    let raw = Box::into_raw(Box::new(val));
    if let Err(e) = host_try(|eb| unsafe {
        sift_cpg_mcxt_register_drop(cx, raw.cast(), drop_boxed::<T>, ptr::null_mut(), eb)
    }) {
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
        _pad0: [0; 3],
        key: ptr::null(),
        dict: ptr::null(),
        count: ptr::null(),
        nmeas: 0,
        meas: [0; SIFT_SRC_MAX_MEAS],
        _pad1: 0,
        nn: [ptr::null(); SIFT_SRC_MAX_MEAS],
        sum: [ptr::null(); SIFT_SRC_MAX_MEAS],
        sumf: [ptr::null(); SIFT_SRC_MAX_MEAS],
        min: [ptr::null(); SIFT_SRC_MAX_MEAS],
        max: [ptr::null(); SIFT_SRC_MAX_MEAS],
        grain: 0,
        _pad2: 0,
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
        _pad0: 0,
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
        _pad0: [0; 7],
        min: 0,
        max: 0,
        min_f: 0.0,
        max_f: 0.0,
        has_sums: false,
        _pad1: [0; 7],
        sum: [0; 2],
        sumsq: [0; 2],
        sum_f: 0.0,
        has_nan: false,
        overflow: false,
        is_const: false,
        loose: false,
        _pad2: [0; 4],
    }
}
