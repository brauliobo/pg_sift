use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::src::SiftVecC;
use crate::abi::ws::{SIFT_SRC_CAL, SiftSrcUnitC};
use crate::amscan::pg::status_from_res;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::SCV_CODE;
use crate::engine::cube_abi::{SiftF1UnitSinkC, SiftSrcPresenceC, SiftSrcRollupNeedC};
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::preagg_orch::{AggAccC, SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC};
use crate::execution_kernels::agg_abi::CSiftAggScanStats;
use crate::pagg::reader_preagg::SiftSrcPreaggC;
use crate::root::rel_cache_api::col_pre_stats_impl;
use crate::root::scan_sample_exports::SiftRollupCoverDescC;
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg_leaf;
pub(crate) unsafe fn sift_cpg_f1_agg_takes_cells(g: *mut c_void) -> bool {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 0, p0: g);
    let _ = unsafe { r.try_call() };
    r.b0
}
pub(crate) unsafe fn sift_cpg_f1_agg_merge_cells(
    g: *mut c_void,
    keys: *const *mut SiftVecC,
    acc: *const AggAccC,
    n: u16,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: g, p1: keys.cast_mut(), p2: acc.cast_mut(), u32s_0: u32::from(n));
    status_from_res(unsafe { r.try_call() }, eb)
}
pub(crate) unsafe fn sift_cpg_f1_agg_merge_dist(
    g: *mut c_void,
    agg: c_int,
    v: *mut SiftVecC,
    n: u16,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: g, p1: v, i32s_3: agg, u32s_0: u32::from(n));
    status_from_res(unsafe { r.try_call() }, eb)
}
pub(crate) unsafe fn sift_cpg_f1_agg_sketch_acc(
    blob: *const u8,
    ucx: *mut HostMemCtx,
    out: *mut AggAccC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 3, p0: blob.cast_mut(), p1: ucx, p2: out);
    status_from_res(unsafe { r.try_call() }, eb)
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
fn unit_req(
    op: c_int,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> ParallelPlanner {
    let unit = u.cast_mut();
    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: op, p0: rd.cast_mut(), p1: src, p2: unit)
}
unsafe fn run_rd(
    mut r: ParallelPlanner,
    eb: *mut SiftErrBuf,
    read: impl FnOnce(&ParallelPlanner),
) -> SiftStatus {
    let res = unsafe { r.try_call() };
    if res.is_ok() {
        read(&r);
    }
    status_from_res(res, eb)
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_rows(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    out: *mut c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = unit_req(0, rd, src, u);
    unsafe { run_rd(r, eb, |r| *out = r.i32s_3) }
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_agg(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcUnitAggC,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        p3: z.cast(),
        ..unit_req(1, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) struct SiftCpgF1rdUnitHistArgs<'a0> {
    pub(crate) rd: *const c_void,
    pub(crate) src: *mut c_void,
    pub(crate) u: *const SiftSrcUnitC,
    pub(crate) dim: c_int,
    pub(crate) need: *const SiftSrcRollupNeedC,
    pub(crate) h: *mut SiftSrcHistC,
    pub(crate) out: *mut bool,
    pub(crate) eb: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_hist(
    SiftCpgF1rdUnitHistArgs {
        rd,
        src,
        u,
        dim,
        need,
        h,
        out,
        eb,
    }: SiftCpgF1rdUnitHistArgs<'_>,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: dim,
        p3: need.cast_mut().cast(),
        p4: h.cast(),
        ..unit_req(2, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) struct SiftCpgF1rdUnitRollupArgs<'a0> {
    pub(crate) rd: *const c_void,
    pub(crate) src: *mut c_void,
    pub(crate) u: *const SiftSrcUnitC,
    pub(crate) list: c_int,
    pub(crate) need: *const SiftSrcRollupNeedC,
    pub(crate) ru: *mut SiftSrcRollupC,
    pub(crate) out: *mut bool,
    pub(crate) eb: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_rollup(
    SiftCpgF1rdUnitRollupArgs {
        rd,
        src,
        u,
        list,
        need,
        ru,
        out,
        eb,
    }: SiftCpgF1rdUnitRollupArgs<'_>,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: list,
        p3: need.cast_mut().cast(),
        p4: ru.cast(),
        ..unit_req(3, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_presence(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        p3: p.cast(),
        ..unit_req(4, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_hll(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    blob: &mut *const u8,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        ..unit_req(5, rd, src, u)
    };
    unsafe {
        run_rd(r, eb, |r| {
            *blob = r.p3.cast();
            *out = r.b0;
        })
    }
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_except(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        ..unit_req(6, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_keeps_except(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        ..unit_req(7, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) unsafe fn sift_cpg_f1rd_unit_seg(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> *const sift_pg_col::host::types::SiftColSegmentC {
    let mut r = unit_req(8, rd, src, u);
    let _ = unsafe { r.try_call() };
    r.p3.cast()
}
pub(crate) unsafe fn sift_cpg_f1rd_seg_hist(
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    leaf: c_int,
    h: *mut SiftSrcHistC,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        p3: h.cast(),
        ..unit_req(9, rd, src, u)
    };
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) struct SiftCpgF1rdSegCountArgs<'a0, 'a1> {
    pub(crate) rd: *const c_void,
    pub(crate) src: *mut c_void,
    pub(crate) u: *const SiftSrcUnitC,
    pub(crate) leaf: c_int,
    pub(crate) op: c_int,
    pub(crate) vp: *const u8,
    pub(crate) vl: u32,
    pub(crate) rows: &'a0 mut u64,
    pub(crate) out: &'a1 mut bool,
    pub(crate) eb: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cpg_f1rd_seg_count(
    SiftCpgF1rdSegCountArgs {
        rd,
        src,
        u,
        leaf,
        op,
        vp,
        vl,
        rows,
        out,
        eb,
    }: SiftCpgF1rdSegCountArgs<'_, '_>,
) -> SiftStatus {
    let r = ParallelPlanner {
        i32s_3: leaf,
        i32s_4: op,
        p3: vp.cast_mut().cast(),
        u32s_0: vl,
        ..unit_req(10, rd, src, u)
    };
    unsafe {
        run_rd(r, eb, |r| {
            *rows = r.u64s_0;
            *out = r.b0;
        })
    }
}
pub(crate) unsafe fn sift_cpg_f1_sink_offer(
    s: *const SiftF1UnitSinkC,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
    out: *mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 3, p0: s.cast_mut(), p1: rd.cast_mut(), p2: src, p3: u.cast_mut());
    unsafe { run_rd(r, eb, |r| *out = r.b0) }
}
pub(crate) unsafe fn sift_cpg_f1_pre_stats_ratio(
    index: *mut HostRel,
    ratio: &mut f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pre_p = col_pre_stats_impl(index, false)?;
        let pre = &*pre_p.cast::<crate::root::relation_access::SiftColPreStatsC>();
        *ratio = (pre.rows / pre.units.max(1.0)).min(1.0);
        Ok(())
    }
}
pub(crate) unsafe fn sift_cpg_f1_leaf_typid_text(
    va: *const c_void,
    leaf: c_int,
    typid: &mut u32,
    is_text: &mut bool,
) {
    unsafe {
        let a = &*va.cast::<SiftSrcFoldArgsC>();
        let mut rlay =
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: a.host, b0: a.is_table);
        let _ = rlay.try_call();
        let lay = rlay.p3.cast::<SiftSrcLayoutC>();
        let l = &*(*lay).leaf.add(leaf as usize);
        *is_text = l.vtype == SCV_CODE;
        *typid = if leaf < SIFT_SRC_CAL { l.typid } else { 0 };
    }
}
pub(crate) unsafe fn sift_cpg_f1_preagg_rollups(
    pa_p: *const c_void,
    rds: *mut SiftRollupCoverDescC,
    nr: &mut c_int,
) {
    unsafe {
        let pa = &*pa_p.cast::<SiftSrcPreaggC>();
        *nr = pa.nrollups;
        for r in 0..pa.nrollups as usize {
            let ru = &pa.rollup[r];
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
