use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::src::SiftVecC;
use crate::abi::ws::{SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC};
use crate::engine::cube_abi::{SiftF1UnitSinkC, SiftSrcPresenceC, SiftSrcRollupNeedC};
use crate::engine::stored::{GroupTable, Scratch, SegmentId, UnitReader, VectorColumn};
use crate::execution_kernels::agg_abi::CSiftAggScanStats;
use crate::root::rel_cache_api::col_pre_stats_impl;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_base::pg_leaf;

pub(crate) fn sift_cpg_f1_agg_takes_cells(g: GroupTable) -> bool {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 0, p0: g.as_ptr());
    let _ = unsafe { r.try_call() };
    r.b0
}

pub(crate) fn sift_cpg_f1_agg_merge_cells(
    g: GroupTable,
    keys: &mut [VectorColumn<'_>],
    acc: &[Acc],
    n: u16,
) -> Result<(), SiftError> {
    let keys: Vec<_> = keys.iter_mut().map(|key| ptr::from_mut(&mut key.vector)).collect();
    let keys_ptr = if keys.is_empty() { ptr::null_mut() } else { keys.as_ptr().cast_mut() };
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: g.as_ptr(), p1: keys_ptr, p2: acc.as_ptr().cast_mut(), u32s_0: u32::from(n));
    unsafe { r.try_call() }
}

pub(crate) fn sift_cpg_f1_agg_merge_dist(g: GroupTable, agg: c_int, v: &mut SiftVecC, n: u16) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: g.as_ptr(), p1: ptr::from_mut(v), i32s_3: agg, u32s_0: u32::from(n));
    unsafe { r.try_call() }
}

pub(crate) fn sift_cpg_f1_stats_add(s: &mut CSiftAggScanStats, pz: u64, pa: u64, ps: u64, pd: u64, pn: u64, er: u64) {
    s.grans_pruned_zone += pz;
    s.grans_preagg += pa;
    s.grans_preagg_super += ps;
    s.grans_preagg_delta += pd;
    s.grans_preagg_net += pn;
    s.grans_except_read += er;
}

fn unit_req(op: c_int, u: &UnitReader<'_>) -> ParallelPlanner {
    let (rd, src, unit) = u.raw_parts();
    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: op, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut())
}

unsafe fn run_rd<T>(mut r: ParallelPlanner, read: impl FnOnce(&ParallelPlanner) -> T) -> Result<T, SiftError> {
    unsafe { r.try_call()? };
    Ok(read(&r))
}

pub(crate) fn sift_cpg_f1rd_unit_rows(u: &UnitReader<'_>) -> Result<c_int, SiftError> {
    unsafe { run_rd(unit_req(0, u), |r| r.i32s_3) }
}

pub(crate) fn sift_cpg_f1rd_unit_agg(
    u: &UnitReader<'_>,
    leaf: c_int,
    z: &mut SiftSrcUnitAggC,
) -> Result<bool, SiftError> {
    let r = ParallelPlanner { i32s_3: leaf, p3: ptr::from_mut(z).cast(), ..unit_req(1, u) };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sift_cpg_f1rd_unit_hist(
    u: &UnitReader<'_>,
    dim: c_int,
    need: &SiftSrcRollupNeedC,
    h: &mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    let r = ParallelPlanner {
        i32s_3: dim,
        p3: ptr::from_ref(need).cast::<core::ffi::c_void>().cast_mut(),
        p4: ptr::from_mut(h).cast(),
        ..unit_req(2, u)
    };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sift_cpg_f1rd_unit_rollup(
    u: &UnitReader<'_>,
    list: c_int,
    need: Option<&SiftSrcRollupNeedC>,
    ru: &mut SiftSrcRollupC,
) -> Result<bool, SiftError> {
    let need_p = need.map_or(ptr::null_mut(), |n| ptr::from_ref(n).cast::<core::ffi::c_void>().cast_mut());
    let r = ParallelPlanner { i32s_3: list, p3: need_p, p4: ptr::from_mut(ru).cast(), ..unit_req(3, u) };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sift_cpg_f1rd_unit_presence(
    u: &UnitReader<'_>,
    leaf: c_int,
    p: &mut SiftSrcPresenceC,
) -> Result<bool, SiftError> {
    let r = ParallelPlanner { i32s_3: leaf, p3: ptr::from_mut(p).cast(), ..unit_req(4, u) };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sketch_acc(u: &UnitReader<'_>, leaf: c_int, scratch: &Scratch) -> Result<Option<Acc>, SiftError> {
    let mut r = ParallelPlanner { i32s_3: leaf, ..unit_req(5, u) };
    unsafe {
        r.try_call()?;
        if !r.b0 || r.p3.is_null() {
            return Ok(None);
        }
        let mut acc = Acc::default();
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 3, p0: r.p3, p1: scratch.as_ptr(), p2: ptr::from_mut(&mut acc)).try_run()?;
        Ok(Some(acc))
    }
}

pub(crate) fn sift_cpg_f1rd_unit_except(u: &UnitReader<'_>, leaf: c_int) -> Result<bool, SiftError> {
    let r = ParallelPlanner { i32s_3: leaf, ..unit_req(6, u) };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sift_cpg_f1rd_unit_keeps_except(u: &UnitReader<'_>, leaf: c_int) -> Result<bool, SiftError> {
    let r = ParallelPlanner { i32s_3: leaf, ..unit_req(7, u) };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sift_cpg_f1rd_unit_seg(u: &UnitReader<'_>) -> Result<Option<SegmentId>, SiftError> {
    unsafe {
        let r = unit_req(8, u).try_run()?;
        if r.p3.is_null() {
            return Ok(None);
        }
        let seg = crate::seg::segment::Segment::from_ref(&*r.p3.cast());
        Ok(Some(SegmentId {
            locator: crate::leaf::segment_callbacks::sift_r3_rel_locator(seg),
            generation: seg.entry.seg_gen,
        }))
    }
}

pub(crate) fn sift_cpg_f1rd_seg_hist(u: &UnitReader<'_>, leaf: c_int, h: &mut SiftSrcHistC) -> Result<bool, SiftError> {
    let r = ParallelPlanner { i32s_3: leaf, p3: ptr::from_mut(h).cast(), ..unit_req(9, u) };
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn sift_cpg_f1rd_seg_count(
    u: &UnitReader<'_>,
    leaf: c_int,
    op: c_int,
    text: &[u8],
) -> Result<Option<u64>, SiftError> {
    let r = ParallelPlanner {
        i32s_3: leaf,
        i32s_4: op,
        p3: text.as_ptr().cast::<core::ffi::c_void>().cast_mut(),
        u32s_0: text.len() as u32,
        ..unit_req(10, u)
    };
    unsafe { run_rd(r, |r| r.b0.then_some(r.u64s_0)) }
}

pub(crate) fn sift_cpg_f1_sink_offer(s: &SiftF1UnitSinkC, u: &UnitReader<'_>) -> Result<bool, SiftError> {
    let (rd, src, unit) = u.raw_parts();
    let r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 3, p0: ptr::from_ref(s).cast_mut(), p1: rd.cast_mut(), p2: src, p3: unit.cast_mut());
    unsafe { run_rd(r, |r| r.b0) }
}

pub(crate) fn rows_per_unit_share(index: &HostRel) -> Result<f64, SiftError> {
    unsafe {
        let stats = col_pre_stats_impl(index, false)?.cast::<crate::root::relation_access::SiftColPreStatsC>();
        Ok(((*stats).rows / (*stats).units.max(1.0)).min(1.0))
    }
}
