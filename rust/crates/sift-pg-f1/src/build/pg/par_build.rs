use crate::abi::bm::SiftMemTrackerC;
#[cfg(feature = "testing")]
use crate::abi::pg_req::ERRCODE_INTERNAL_ERROR;
use crate::abi::pg_req::ERRCODE_PROGRAM_LIMIT_EXCEEDED;
use crate::abi::pg_req::{ParallelWorker, RootDescriptor};
use crate::bm25::SiftSegEntry;
use crate::build::pg::btree::{BtPlan, BtRange, colb_btree_scan};
use crate::build::pg::ops::sift_r3_bld_segs_bound;
use crate::build::pg::ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, PROGRESS_SCAN_BLOCKS_TOTAL, SIFT_COL_PHASE_SCAN, SIFT_COL_PHASE_WRITE,
    SIFT_DIR_WIDE_MAX_I32, SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_TEST_PHASE_COL_BUILD_SCAN,
    SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_WRITE_SHARED, build_env_info, col_rel_info, colb_scan_report,
    colb_scan_watch, pg_build_heap_total, pg_mem_assert_within, pg_mem_budget, pg_mem_init_sub, pg_progress_update,
    pg_rel_nblocks, pg_test_phase_wait, pg_wt_begin, pg_wt_finish,
};
use crate::build::pg::run::{colb_begin, colb_end, colb_scan_sb};
use crate::build::ranges::sift_rs_colb_publish;
use crate::build::run::sift_rs_colb_budget;
use crate::build::sift_r3_bld_init_meta;
use crate::keycols::point_auto::sift_rs_col_build_gap;
use crate::leaf::pg;
use crate::root::c_logic_exports::{sift_rs_col_merge_slice_room, sift_rs_col_par_participants};
use crate::root::pg_callbacks::{f1_limit_get, opt_cstr, pg_error, rel_meta_info};
use crate::root::rowkey::sift_col_track_on;
use crate::store::freelist_ops::sift_rs_f1_alloc_extent;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, HostSnap, PgIndexInfo};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel};
use sift_pg_base::pg_leaf;
const PAR_MAX_WORKERS: i64 = 15;
const PAR_BUILD_ROWS: i64 = 150_000;
const SIFT_PT_FREE: u16 = 9;
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_workers: core::sync::atomic::AtomicI32;
}
#[inline]
const fn maxalign(v: usize) -> usize {
    (v + 7) & !7
}
pub(crate) fn colp_part_size(segcap: c_int) -> usize {
    let seg_off = maxalign(size_of::<c_int>());
    maxalign(seg_off + (segcap as usize) * size_of::<SiftSegEntry>())
}
use super::ops::BuildResult;
use core::ptr::NonNull;
use sift_abi::handles::SiftColParGate;
fn worker_build(r: &ParallelWorker) -> Result<ParallelColumnBuild, SiftError> {
    Ok(ParallelColumnBuild {
        state: NonNull::new(r.p2).ok_or_else(|| SiftError::invariant("missing build state"))?,
        parts: NonNull::new(r.p3.cast()).ok_or_else(|| SiftError::invariant("missing build output"))?,
        snapshot: NonNull::new(r.p7.cast()).ok_or_else(|| SiftError::invariant("missing build snapshot"))?,
    })
}
struct ParallelBuildParts {
    base: NonNull<u8>,
    cap: usize,
}
impl ParallelBuildParts {
    fn offset(&self, slot: usize) -> usize {
        slot * colp_part_size(self.cap as i32)
    }
    unsafe fn publish(&self, slot: usize, entries: &[SiftSegEntry]) {
        unsafe {
            let base = self.base.add(self.offset(slot));
            sift_pg_base::guard::copy_opt(
                entries.as_ptr(),
                base.add(maxalign(size_of::<c_int>())).cast().as_ptr(),
                entries.len(),
            );
            base.cast::<c_int>().write(entries.len() as i32);
        }
    }
    unsafe fn collect(&self, slots: c_int) -> Result<Vec<SiftSegEntry>, SiftError> {
        let mut segs = Vec::new();
        for i in 0..slots as usize {
            unsafe {
                let base = self.base.add(self.offset(i));
                let n = base.cast::<c_int>().read() as usize;
                if n > self.cap {
                    return Err(SiftError::invariant("invalid parallel build segment count"));
                }
                if segs.len() + n > SIFT_DIR_WIDE_MAX_I32 as usize {
                    pg_error(
                        ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                        &format!("sift_col build needs more than {SIFT_DIR_WIDE_MAX_I32} segments"),
                        None,
                        Some("Raise maintenance_work_mem: each segment holds up to half of it."),
                    )?;
                }
                segs.extend_from_slice(opt_slice(base.add(maxalign(size_of::<c_int>())).cast().as_ptr(), n));
            }
        }
        Ok(segs)
    }
}
struct BuildGate<'a>(sift_pg_base::pg::borrow::PgRef<'a, SiftColParGate>);
impl BuildGate<'_> {
    unsafe fn from_worker(worker: &ParallelWorker) -> Result<Self, SiftError> {
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(worker.p3) }
            .map(Self)
            .ok_or_else(|| SiftError::invariant("missing worker gate"))
    }
    fn call(&self, op: i32, heap: f64, index: f64) -> Result<(f64, f64), SiftError> {
        let mut r = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 5, i32s_2: op, p0: self.0.as_ptr(), f64s_0: heap, f64s_1: index);
        unsafe { r.try_call()? };
        Ok((r.f64s_0, r.f64s_1))
    }
    fn init(&self) -> Result<(), SiftError> {
        self.call(0, 0., 0.).map(drop)
    }
    fn open(&self) -> Result<(), SiftError> {
        self.call(1, 0., 0.).map(drop)
    }
    fn wait(&self) -> Result<(), SiftError> {
        self.call(2, 0., 0.).map(drop)
    }
    fn publish(&self, heap: f64, index: f64) -> Result<(), SiftError> {
        self.call(3, heap, index).map(drop)
    }
    fn counts(&self) -> Result<(f64, f64), SiftError> {
        self.call(4, 0., 0.)
    }
}
unsafe fn colp_finish_part(
    mut b: Box<ColBuild<'_>>,
    output: ParallelBuildParts,
    slot: c_int,
    wt: &sift_abi::HostWriteTarget,
    gate: BuildGate<'_>,
    result: Result<f64, SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let result = result.and_then(|tuples| {
            colb_end(&mut b)?;
            output.publish(slot as usize, &b.segs);
            Ok(tuples)
        });
        colb_scan_watch(None);
        let reltuples = result?;
        pg_wt_finish(wt.as_ptr().cast())?;
        gate.publish(reltuples, b.indexed)?;
        drop(b);
        Ok(())
    }
}
unsafe fn participate(
    build: &ParallelColumnBuild,
    slot: c_int,
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
) -> Result<(), SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0:build.state.as_ptr()).try_run()?;
        let (nblocks, nsbs, budget, segcap, nlaunched, is_conc) =
            (rs.u32s_0, rs.u32s_1, rs.u64s_0 as usize, rs.i32s_3, rs.i32s_4, rs.b3);
        let (next_p, scan_p, gate) = (rs.p1, rs.p2, BuildGate::from_worker(&rs)?);
        let output = ParallelBuildParts { base: build.parts, cap: segcap as usize };
        let wt = pg_wt_begin(index, SIFT_WRITE_SHARED)?;
        let mut b = colb_begin(index, wt, budget, segcap, true, nlaunched + 1, !is_conc)?;
        let run_res = (|| -> Result<f64, SiftError> {
            colb_scan_watch(scan_p.cast::<sift_abi::handles::ColScanAcc>().as_ref());
            let (mut reltuples, mut sb) = (0.0f64, slot as u32);
            loop {
                if sb >= nsbs {
                    break;
                }
                #[cfg(feature = "testing")]
                if crate::build::SIFT_TEST_COL_FAIL_SB.load(Ordering::Relaxed) == (sb + 1) as i32 {
                    return (pg_error(
                        ERRCODE_INTERNAL_ERROR,
                        &format!("sift test: the participant of superblock {sb} fails"),
                        None,
                        None,
                    ))
                    .map(|()| 0.0);
                }
                reltuples += colb_scan_sb(&mut b, heap, info, build.snapshot.as_ref(), sb, nblocks)?;
                let rf = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 2, p0: next_p).try_run()?;
                sb = rf.u32s_0;
            }
            Ok(reltuples)
        })();
        colp_finish_part(b, output, slot, wt, gate, run_res)
    }
}
struct SharedMerge {
    state: NonNull<c_void>,
    output: NonNull<SiftSegEntry>,
}
unsafe fn merge_slices(merge: &SharedMerge, index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 1, p0:merge.state.as_ptr()).try_run()?;
        let (n, nslices, npart, nmax) = (rs.i32s_3, rs.i32s_4, rs.i32s_5, rs.u64s_0 as i32);
        let next_p = rs.p1;
        let input = crate::guard::opt_slice(rs.p2.cast(), n as usize);
        loop {
            let rf = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 2, p0: next_p).try_run()?;
            let i = rf.u32s_0;
            if i >= nslices as u32 {
                break;
            }
            let dst = merge.output.as_ptr().add((i as usize) * (nmax as usize));
            let output = crate::guard::opt_slice_mut(dst, nmax as usize);
            crate::maint::maintenance_exports::merge_slice(index, input, i as i32, nslices, npart, output)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_colp_merge(
    index: &HostRel,
    in_segs: &[SiftSegEntry],
    nworkers: c_int,
    nslices: c_int,
    start: i64,
    partitions: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let rent = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 0, b0: false).try_run()?;
        let ldr = rent
            .p0
            .cast::<sift_abi::HostParallelLeader>()
            .as_ref()
            .ok_or_else(|| SiftError::invariant("missing parallel leader"))?;
        let n = in_segs.len() as i32;
        let rwb = pg::col_merge_writer_budget(nworkers + 1)?;
        let nmax = sift_rs_col_merge_slice_room(in_segs, rwb, nslices, SIFT_DIR_WIDE_MAX_I32 as u64);
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let sh_sz = rsz.u64s_2 as usize + (n as usize) * size_of::<SiftSegEntry>();
        let out_sz = (nslices as usize) * (nmax as usize) * size_of::<SiftSegEntry>();
        let rsup =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 1, p0:ldr.as_ptr(), p1: c"sift_col_merge_worker".as_ptr().cast_mut(), i32s_2: nworkers, u64s_0: sh_sz as u64, u64s_1: out_sz as u64, b1: false).try_run()?
    ;
        if !rsup.b0 {
            return Ok(false);
        }
        let merge = SharedMerge {
            state: NonNull::new(rsup.p3.cast()).ok_or_else(|| SiftError::invariant("missing merge state"))?,
            output: NonNull::new(rsup.p4.cast::<SiftSegEntry>())
                .ok_or_else(|| SiftError::invariant("missing merge output"))?,
        };
        let rinit =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 1, p0:merge.state.as_ptr(), u32s_0: index.oid(), i32s_3: n, i32s_4: nslices, i32s_5: nworkers + 1, u64s_0: nmax as u64, b0: true).try_run()?
    ;
        let (next_p, in_dst) = (rinit.p1, rinit.p2.cast::<SiftSegEntry>());
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 0, p0: next_p, u32s_0: 0).try_run()?;
        sift_pg_base::guard::copy_opt(in_segs.as_ptr(), in_dst, in_segs.len());
        sift_pg_base::zero::zero_slice(merge.output.as_ptr().cast::<u8>(), out_sz);
        let rln = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 2, p0:ldr.as_ptr(), p1: index.as_ptr(), i32s_2: nworkers)
            .try_run()?;
        if !rln.b0 {
            return Ok(false);
        }
        merge_slices(&merge, index)?;
        let _rw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0:ldr.as_ptr(), b0: true).try_run()?;
        let made: Vec<_> = opt_slice(merge.output.as_ptr(), nslices as usize * nmax as usize)
            .iter()
            .copied()
            .filter(|e| e.ndocs > 0)
            .collect();
        let _rend = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0:ldr.as_ptr(), b0: false).try_run()?;
        crate::maint::merge::driver::merge_switch_impl(
            index,
            in_segs,
            &made,
            start,
            0,
            if partitions { made.len() as i32 } else { 0 },
            None,
            None,
        )?;
        Ok(true)
    }
}
pub(crate) unsafe fn sift_colp_build_impl(
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
) -> Result<Option<BuildResult>, SiftError> {
    unsafe {
        let max_w = f1_limit_get(c"par_build_workers", PAR_MAX_WORKERS) as i32;
        let rii = pg::ii_broken_hot_chain(info.as_ptr(), false, false);
        let is_conc = rii.0;
        let mut nworkers = rii.2.min(max_w);
        let cr = col_rel_info(index, None)?;
        #[cfg(feature = "testing")]
        let par_always = crate::build::SIFT_TEST_COL_PARALLEL_ALWAYS.load(Ordering::Relaxed);
        #[cfg(not(feature = "testing"))]
        let par_always = false;
        if cr.key_cut && !par_always {
            return Ok(None);
        }
        let rpw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 4, p0: heap.as_ptr()).try_run()?;
        if rpw.i32s_3 < 0 {
            let limit = f1_limit_get(c"par_build_rows", PAR_BUILD_ROWS);
            let rest = pg::scan_table_relation_estimate_size(heap.as_ptr())?;
            let tuples = rest.1;
            let env = build_env_info();
            if limit != PAR_BUILD_ROWS || env.min_parallel_table_scan_size < 1024 {
                let scale = (f64::from(env.min_parallel_table_scan_size) / 1024.0).min(1.0);
                let cap = (tuples / (limit as f64 * scale)).min(f64::from(max_w)) as i32 - 1;
                nworkers = nworkers.min(cap);
            } else {
                let im = rel_meta_info(index)?;
                let has_pt = opt_cstr(index, 1).is_some_and(|s| !s.is_empty());
                nworkers = sift_rs_col_par_participants(tuples, im.natts, has_pt, nworkers.min(max_w) + 1) - 1;
            }
        }
        if nworkers < 1 {
            return Ok(None);
        }
        let rent = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 0, b0: is_conc).try_run()?;
        let ldr = rent
            .p0
            .cast::<sift_abi::HostParallelLeader>()
            .as_ref()
            .ok_or_else(|| SiftError::invariant("missing parallel leader"))?;
        let nblocks = pg_rel_nblocks(heap)?;
        let nsbs = ((u64::from(nblocks) + u64::from(SIFT_SB_PAGES) - 1) >> SIFT_SB_SHIFT) as u32;
        let segcap = sift_r3_bld_segs_bound(index, nsbs)?;
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let parts_sz = colp_part_size(segcap) * (nworkers as usize + 1);
        let rsup = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 1, p0:ldr.as_ptr(), p1: c"sift_col_build_worker".as_ptr().cast_mut(), i32s_2: nworkers, u64s_0: rsz.u64s_1, u64s_1: parts_sz as u64, b1: is_conc);
        let Some(build) = setup_build(rsup)? else {
            return Ok(None);
        };
        let im = rel_meta_info(index)?;
        let rinit =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0:build.state.as_ptr(), u32s_0: im.indrelid, u32s_1: im.oid, u32s_2: nblocks, u32s_3: nsbs, i32s_3: nworkers + 1, i32s_4: segcap, u64s_0:  sift_rs_colb_budget(nworkers + 1)  as u64, b0: true, b1: is_conc).try_run()?
    ;
        let (next_p, scan_p, gate) = (rinit.p1, rinit.p2, BuildGate::from_worker(&rinit)?);
        {
            gate.init()?;

            pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 0, p0: next_p, u32s_0: 0).try_run()?;
        }
        let Some(nlaunched) = launch_build(ldr, index, nworkers)? else {
            return Ok(None);
        };

        let gapn = if nlaunched > 0 { sift_rs_col_build_gap(heap, index)? } else { 0 };
        #[cfg(feature = "testing")]
        let gapn = {
            let ov = crate::build::SIFT_TEST_COL_GAP_BLOCKS.load(Ordering::Relaxed);
            if ov >= 0 { ov as u32 } else { gapn }
        };
        let gap = if gapn > 0 { sift_rs_f1_alloc_extent(index, gapn, SIFT_PT_FREE, 0, None)? } else { 0 };
        let eff_budget = sift_rs_colb_budget(nlaunched + 1);
        let mut rset = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0:build.state.as_ptr(), u32s_2: gap, u32s_3: gapn, i32s_3: nlaunched, u64s_0: eff_budget as u64, b2: true);
        {
            rset.try_call()?;
            let _rnw =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 1, p0: next_p, u32s_0: (nlaunched + 1) as u32)
                    .try_run()?;
            gate.open()?;
            pg_build_heap_total(heap.as_ptr())?;
            pg_progress_update(PROGRESS_SCAN_BLOCKS_TOTAL, i64::from(nblocks))?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN)?;
            participate(&build, nlaunched, heap, index, info)?;
            let _rw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0:ldr.as_ptr(), b0: true).try_run()?;
            colb_scan_report(
                index,
                scan_p
                    .cast::<sift_abi::handles::ColScanAcc>()
                    .as_ref()
                    .ok_or_else(|| SiftError::invariant("missing scan stats"))?,
            )?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE)?;
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
        }
        let (heap_tuples, index_tuples) = gate.counts()?;
        #[cfg(feature = "testing")]
        sift_test_col_workers.store(nlaunched, Ordering::Relaxed);
        let mut segs = ParallelBuildParts { base: build.parts, cap: segcap as usize }.collect(nlaunched + 1)?;
        let nmerge = if is_conc { 0 } else { nlaunched };
        let _rend = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0:ldr.as_ptr(), b0: false).try_run()?;
        let stamped = !is_conc && sift_col_track_on(index.as_ptr());
        sift_rs_colb_publish(index, &mut segs, stamped)?;
        crate::maint::sql_worker::build_merge_impl(sift_pg_base::pg::held(index.as_ptr()), gap, gapn, nmerge)?;
        build_result(heap_tuples, index_tuples)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_merge_worker(_seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        run_worker(toc.cast::<sift_pg_sys::pg::shm_toc>().as_ref(), |rwb| {
            merge_slices(
                &SharedMerge {
                    state: NonNull::new(rwb.p2).ok_or_else(|| SiftError::invariant("missing merge state"))?,
                    output: NonNull::new(rwb.p3.cast()).ok_or_else(|| SiftError::invariant("missing merge output"))?,
                },
                &*rwb.p5.cast(),
            )
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_build_worker(_seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        run_worker(toc.cast::<sift_pg_sys::pg::shm_toc>().as_ref(), |rwb| {
            let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0: rwb.p2).try_run()?;
            BuildGate::from_worker(&rs)?.wait()?;
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN)?;
            let build = worker_build(rwb)?;
            participate(&build, rwb.i32s_2, &*rwb.p4.cast(), &*rwb.p5.cast(), &*rwb.p6)
        })
    }
}
unsafe fn bt_range_of(build: &ParallelColumnBuild, i: u32) -> Result<BtRange, SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0:build.state.as_ptr()).try_run()?;
        let nbound = rs.u64s_2 as u32;
        let ubase = rs.p4.cast::<u32>();
        let mut p = rs.p5;
        let nulls = i == nbound + 1;
        let has_lo = !nulls && i >= 1;
        let has_hi = !nulls && i < nbound;
        let (mut lo, mut hi) = (0usize, 0usize);
        let lim = i.min(nbound.saturating_sub(1));
        if nbound > 0 {
            for k in 0..=lim {
                let rr = pg::datum_restore(p)?;
                p = rr.1.cast();
                let key = rr.0 as usize;
                if i > 0 && k == i - 1 {
                    lo = key;
                }
                if k == i {
                    hi = key;
                }
            }
        }
        Ok(BtRange {
            nulls,
            has_lo,
            has_hi,
            lo,
            hi,
            unit_base: *ubase.add(i as usize),
            unit_limit: if i < nbound + 1 { *ubase.add(i as usize + 1) } else { 0 },
        })
    }
}
unsafe fn bt_participate(
    build: &ParallelColumnBuild,
    slot: c_int,
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
) -> Result<(), SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0:build.state.as_ptr()).try_run()?;
        let (btree, budget, segcap, nslots, nranges) =
            (rs.u32s_2, rs.u64s_0 as usize, rs.i32s_3, rs.i32s_4, rs.u64s_1 as u32);
        let (next_p, scan_p, gate) = (rs.p1, rs.p2, BuildGate::from_worker(&rs)?);
        let output = ParallelBuildParts { base: build.parts, cap: segcap as usize };
        let wt = pg_wt_begin(index, SIFT_WRITE_SHARED)?;
        let mut b = colb_begin(index, wt, budget, segcap, true, nslots, false)?;
        let mut mt = SiftMemTrackerC::default();
        pg_mem_init_sub(
            &mut mt,
            c"col_build",
            {
                use sift_pg_base::pg::McxtOps as _;
                sift_pg_base::pg::McxtRef::from_raw(b.cxt.mcxt().as_ptr())
            },
            pg_mem_budget(nslots)?,
        )?;
        let run_res = (|| -> Result<f64, SiftError> {
            colb_scan_watch(scan_p.cast::<sift_abi::handles::ColScanAcc>().as_ref());
            let mut reltuples = 0.0f64;
            loop {
                let rf = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 2, p0: next_p).try_run()?;
                let i = rf.u32s_0;
                if i >= nranges {
                    break;
                }
                let rg = bt_range_of(build, i)?;
                reltuples += colb_btree_scan(&mut b, heap, info, build.snapshot.as_ref(), btree, Some(&rg))?;
                pg_mem_assert_within(&mut mt)?;
            }
            Ok(reltuples)
        })();
        colp_finish_part(b, output, slot, wt, gate, run_res)
    }
}
pub(crate) unsafe fn colb_btree_build_par(
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
    plan: &BtPlan,
    nworkers: c_int,
) -> Result<Option<BuildResult>, SiftError> {
    unsafe {
        let bt = OpenRel::<IndexRel>::open(plan.btree, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let mut rtd = pg_leaf!(RootDescriptor; i32s_0: 1, p0: bt.as_ptr());
        let td_res = rtd.try_call();
        drop(bt);
        td_res?;
        let (attlen, attbyval) = (rtd.i32s_3, rtd.b3);
        if plan.bound.len() < 2 {
            return Ok(None);
        }
        let mut kb = 0usize;
        for bd in &plan.bound {
            let re = (pg::datum_estimate_space(bd.key as u64, attbyval, attlen))?;
            kb += re.0 as usize;
        }
        let nblks = pg_rel_nblocks(heap)?;
        let nsbs = ((u64::from(nblks) + u64::from(SIFT_SB_PAGES) - 1) >> SIFT_SB_SHIFT) as u32;
        let segcap = sift_r3_bld_segs_bound(index, nsbs)?;
        let rii = pg::ii_broken_hot_chain(info.as_ptr(), false, false);
        let is_conc = rii.0;
        let snap = if is_conc { ptr::null_mut() } else { pg::scan_register_snapshot(false)? };
        let rent = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 0, b0: is_conc).try_run()?;
        let ldr = rent
            .p0
            .cast::<sift_abi::HostParallelLeader>()
            .as_ref()
            .ok_or_else(|| SiftError::invariant("missing parallel leader"))?;
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let sh_sz = rsz.u64s_0 as usize + kb;
        let parts_sz = colp_part_size(segcap) * (nworkers as usize + 1);
        let rsup = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 1, p0:ldr.as_ptr(), p1: c"sift_col_btree_worker".as_ptr().cast_mut(), p2: snap, i32s_2: nworkers, u64s_0: sh_sz as u64, u64s_1: parts_sz as u64, b1: true);
        let Some(build) = setup_build(rsup)? else {
            return Ok(None);
        };
        let nb = plan.bound.len().min((nworkers as usize + 1) * 4 - 1);
        let mut rinit = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0:build.state.as_ptr(), u32s_0: heap.oid(), u32s_1: index.oid(), u32s_2: plan.btree, b0: true, b1: is_conc, u64s_0: ( sift_rs_colb_budget(nworkers + 1) ) as u64, i32s_3: segcap, i32s_4: nworkers + 1, i32s_5: (nb + 2) as i32, u64s_1: nb as u64);
        rinit.try_call()?;
        let (next_p, scan_p, gate) = (rinit.p1, rinit.p2, BuildGate::from_worker(&rinit)?);
        let ubase = rinit.p4.cast::<u32>();
        let mut kp = rinit.p5;
        {
            gate.init()?;

            pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 0, p0: next_p, u32s_0: 0).try_run()?;
            *ubase = 0;
            for k in 0..nb {
                let bd = &plan.bound[(k + 1) * plan.bound.len() / (nb + 1)];
                let rser = pg::datum_serialize(kp, bd.key as u64, attbyval, attlen)?;
                kp = rser.cast();
                *ubase.add(k + 1) = (bd.before / 32) as u32 + ((k + 1) as u32) * 1024;
            }
            *ubase.add(nb + 1) = (plan.entries / 32) as u32 + ((nb + 1) as u32) * 1024;
            *ubase.add(nb + 2) = 0;
        }
        let _ = pg::ii_broken_hot_chain(info.as_ptr(), false, true);
        let Some(nlaunched) = launch_build(ldr, index, nworkers)? else {
            return Ok(None);
        };
        let mut rset = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0:build.state.as_ptr(), i32s_3: nlaunched, b2: true);
        {
            rset.try_call()?;
            gate.open()?;
            pg_build_heap_total(heap.as_ptr())?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN)?;
            bt_participate(&build, nlaunched, heap, index, info)?;
            pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0:ldr.as_ptr(), b0: true).try_run()?;
            colb_scan_report(
                index,
                scan_p
                    .cast::<sift_abi::handles::ColScanAcc>()
                    .as_ref()
                    .ok_or_else(|| SiftError::invariant("missing scan stats"))?,
            )?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE)?;
        }
        let (heap_tuples, index_tuples) = gate.counts()?;
        #[cfg(feature = "testing")]
        sift_test_col_workers.store(nlaunched, Ordering::Relaxed);
        let mut segs = ParallelBuildParts { base: build.parts, cap: segcap as usize }.collect(nlaunched + 1)?;
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0:ldr.as_ptr(), b0: false).try_run()?;
        let stamped = !is_conc && sift_col_track_on(index.as_ptr());
        sift_rs_colb_publish(index, &mut segs, stamped)?;
        build_result(heap_tuples, index_tuples)
    }
}
pub(super) fn btree_worker(rwb: &ParallelWorker) -> Result<(), SiftError> {
    unsafe {
        let build = worker_build(rwb)?;
        let rs = pg_leaf!(ParallelWorker;i32s_0:0,i32s_1:8,i32s_2:2,p0:build.state.as_ptr()).try_run()?;
        BuildGate::from_worker(&rs)?.wait()?;
        bt_participate(&build, rwb.i32s_2, &*rwb.p4.cast(), &*rwb.p5.cast(), &*rwb.p6)
    }
}
pub(super) unsafe fn run_worker(
    toc: Option<&sift_pg_sys::pg::shm_toc>,
    work: impl FnOnce(&ParallelWorker) -> Result<(), SiftError>,
) {
    unsafe {
        pg_global::result(|| {
            let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
            let mut wbuf = vec![0u8; rsz.u64s_3 as usize];
            let rwb =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 4, p0: wbuf.as_mut_ptr(), p1:toc.map_or(ptr::null_mut(), |t| ptr::from_ref(t).cast_mut()), b0: true).try_run()?;
            let result = work(&rwb);
            let mut rwe = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 4, p0: wbuf.as_mut_ptr(), b0: false);
            result.and(rwe.try_call())
        });
    }
}
struct ParallelColumnBuild {
    state: NonNull<c_void>,
    parts: NonNull<u8>,
    snapshot: NonNull<HostSnap>,
}
fn setup_build(mut rsup: ParallelWorker) -> Result<Option<ParallelColumnBuild>, SiftError> {
    unsafe { rsup.try_call()? };
    if !rsup.b0 {
        return Ok(None);
    }
    Ok(Some(ParallelColumnBuild {
        state: NonNull::new(rsup.p3.cast()).ok_or_else(|| SiftError::invariant("missing build state"))?,
        parts: NonNull::new(rsup.p4.cast()).ok_or_else(|| SiftError::invariant("missing build output"))?,
        snapshot: NonNull::new(rsup.p5.cast()).ok_or_else(|| SiftError::invariant("missing build snapshot"))?,
    }))
}
unsafe fn launch_build(
    ldr: &sift_abi::HostParallelLeader,
    index: &HostRel,
    nworkers: i32,
) -> Result<Option<i32>, SiftError> {
    unsafe {
        let rln = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 2, p0:ldr.as_ptr(), p1: index.as_ptr(), i32s_2: nworkers)
            .try_run()?;
        if !rln.b0 {
            return Ok(None);
        }
        let nlaunched = rln.i32s_3;
        sift_r3_bld_init_meta(index, false)?;
        Ok(Some(nlaunched))
    }
}
fn build_result(heap_tuples: f64, index_tuples: f64) -> Result<Option<BuildResult>, SiftError> {
    let rres = unsafe { pg::build_alloc(heap_tuples, index_tuples) }?;
    NonNull::new(rres.cast()).map(Some).ok_or_else(|| SiftError::invariant("missing parallel build result"))
}
