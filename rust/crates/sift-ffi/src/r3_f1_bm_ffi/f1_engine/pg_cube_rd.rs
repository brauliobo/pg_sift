//! `SIFT_HOST_TRY`-guarded Format 1 cube/ktab/dict-count reader ops, AST extraction,
//! public C preagg entrypoints, and `f1_preagg_ops` callbacks (`f1_leaf_a2.c` op 2/3).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip2_f1::reader_preagg::SiftSrcPreaggC;
use crate::flip2_f1::store_card::SiftSrcLayoutC;
use crate::r3_aex_ffi::agg_abi::CSiftAggScanStats;
use crate::r3_f1_bm_ffi::f1_engine::SCV_CODE;
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::{
    SiftF1UnitSinkC, SiftSrcPresenceC, SiftSrcRollupNeedC,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::SiftSrcFoldArgsC;
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::{
    AggAccC, SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try};
use crate::r3_f1_bm_ffi::root::rel_cache_ffi::col_pre_stats_impl;
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::SiftRollupCoverDescC;
use crate::r3_f1_ws_ffi::abi::{SIFT_SRC_CAL, SiftSrcUnitC};
use crate::r3_f1_ws_ffi::abi_src::SiftVecC;
use crate::r3_f1_ws_ffi::amscan::pg_ops::status_from_res;

pub(crate) unsafe fn sift_cpg_f1_agg_takes_cells(g: *mut c_void) -> bool {
    let mut r = SiftF1APgReq::sub(1).i(1, 0).i(2, 0).p(0, g);
    let _ = unsafe { f1a2_try(3, &mut r) };
    r.b[0]
}

pub(crate) unsafe fn sift_cpg_f1_agg_merge_cells(
    g: *mut c_void,
    keys: *const *mut SiftVecC,
    acc: *const AggAccC,
    n: u16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 1)
        .p(0, g)
        .p(1, keys.cast_mut().cast())
        .p(2, acc.cast_mut().cast())
        .u(0, u32::from(n));
    status_from_res(unsafe { f1a2_try(3, &mut r) }, eb)
}

pub(crate) unsafe fn sift_cpg_f1_agg_merge_dist(
    g: *mut c_void,
    agg: c_int,
    v: *mut SiftVecC,
    n: u16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 2)
        .p(0, g)
        .p(1, v.cast())
        .i(3, agg)
        .u(0, u32::from(n));
    status_from_res(unsafe { f1a2_try(3, &mut r) }, eb)
}

pub(crate) unsafe fn sift_cpg_f1_agg_sketch_acc(
    blob: *const u8,
    ucx: *mut HostMemCtx,
    out: *mut AggAccC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 3)
        .p(0, blob.cast_mut().cast())
        .p(1, ucx.cast())
        .p(2, out.cast());
    status_from_res(unsafe { f1a2_try(3, &mut r) }, eb)
}

pub(crate) unsafe fn sift_cpg_f1_stats_add(
    st: *mut c_void,
    pz: u64,
    pa: u64,
    ps: u64,
    pd: u64,
    pn: u64,
    er: u64,
) {
    let s = unsafe { &mut *st.cast::<CSiftAggScanStats>() };
    s.grans_pruned_zone += pz;
    s.grans_preagg += pa;
    s.grans_preagg_super += ps;
    s.grans_preagg_delta += pd;
    s.grans_preagg_net += pn;
    s.grans_except_read += er;
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_rows(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 0)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.i32s[3] };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_agg(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcUnitAggC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 1)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf)
        .p(3, z.cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_f1rd_unit_hist(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    dim: c_int,
    need: *const SiftSrcRollupNeedC,
    h: *mut SiftSrcHistC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 2)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, dim)
        .p(3, need.cast_mut().cast())
        .p(4, h.cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_f1rd_unit_rollup(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    list: c_int,
    need: *const SiftSrcRollupNeedC,
    ru: *mut SiftSrcRollupC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 3)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, list)
        .p(3, need.cast_mut().cast())
        .p(4, ru.cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_presence(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 4)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf)
        .p(3, p.cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_hll(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    blob: *mut *const u8,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 5)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf);
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe {
            *blob = r.p[3].cast();
            *out = r.b[0];
        }
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_except(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 6)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf);
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_keeps_except(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 7)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf);
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1rd_unit_seg(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> *const c_void {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 8)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast());
    let _ = unsafe { f1a2_try(2, &mut r) };
    r.p[3]
}

pub(crate) unsafe fn sift_cpg_f1rd_seg_hist(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    h: *mut SiftSrcHistC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 9)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf)
        .p(3, h.cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_f1rd_seg_count(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    vp: *const u8,
    vl: u32,
    rows: *mut u64,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 10)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, u.cast_mut().cast())
        .i(3, leaf)
        .i(4, op)
        .p(3, vp.cast_mut().cast())
        .u(0, vl);
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe {
            *rows = r.u64s[0];
            *out = r.b[0];
        }
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1_sink_offer(
    s: *const SiftF1UnitSinkC,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 3)
        .p(0, s.cast_mut().cast())
        .p(1, rd.cast_mut())
        .p(2, src)
        .p(3, u.cast_mut().cast());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.b[0] };
    }
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_cpg_f1_pre_stats_ratio(
    index: *mut c_void,
    ratio: *mut f64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let pre_p = unsafe { col_pre_stats_impl(index, false)? };
            let pre =
                unsafe { &*pre_p.cast::<crate::r3_f1_bm_ffi::root::a3_rel_am::SiftColPreStatsC>() };
            unsafe { *ratio = (pre.rows / pre.units.max(1.0)).min(1.0) };
            Ok(())
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_f1_leaf_typid_text(
    va: *const c_void,
    leaf: c_int,
    typid: *mut u32,
    is_text: *mut bool,
) {
    let a = unsafe { &*va.cast::<SiftSrcFoldArgsC>() };
    let mut rlay = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 1)
        .p(0, a.host)
        .b(0, a.is_table);
    let _ = unsafe { f1a2_try(2, &mut rlay) };
    let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
    let l = unsafe { &*(*lay).leaf.add(leaf as usize) };
    unsafe {
        *is_text = l.vtype == SCV_CODE;
        *typid = if leaf < SIFT_SRC_CAL { l.typid } else { 0 };
    }
}

pub(crate) unsafe fn sift_cpg_f1_preagg_rollups(
    pa_p: *const c_void,
    rds: *mut SiftRollupCoverDescC,
    nr: *mut c_int,
) {
    let pa = unsafe { &*pa_p.cast::<SiftSrcPreaggC>() };
    unsafe { *nr = pa.nrollups };
    for r in 0..pa.nrollups as usize {
        let ru = &pa.rollup[r];
        unsafe {
            *rds.add(r) = SiftRollupCoverDescC {
                list: ru.list,
                ndims: ru.ndims,
                dims: ru.dim.as_ptr(),
                nmeas: ru.nmeas,
                meas: ru.meas.as_ptr(),
            };
        }
    }
}
