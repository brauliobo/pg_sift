use crate::abi::bm::SiftMemTrackerC;
#[cfg(feature = "testing")]
use crate::abi::pg_req::ERRCODE_INTERNAL_ERROR;
use crate::abi::pg_req::ERRCODE_PROGRAM_LIMIT_EXCEEDED;
use crate::abi::pg_req::{ParallelWorker, RootDescriptor};
use crate::bm25::SiftSegEntry;
use crate::build::pg::btree::{BtPlan, BtRange, colb_btree_scan};
use crate::build::pg::ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, PROGRESS_SCAN_BLOCKS_TOTAL, SIFT_COL_PHASE_SCAN,
    SIFT_COL_PHASE_WRITE, SIFT_DIR_WIDE_MAX_I32, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    SIFT_TEST_PHASE_COL_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_WRITE_SHARED,
    build_env_info, col_rel_info, colb_scan_report, colb_scan_watch, pg_build_heap_total,
    pg_mem_assert_within, pg_mem_budget, pg_mem_init_sub, pg_progress_update, pg_rel_nblocks,
    pg_test_phase_wait, pg_wt_begin, pg_wt_finish,
};
use crate::build::pg::run::{ColbBeginArgs, colb_begin, colb_end, colb_free, colb_scan_sb};
use crate::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::build::run::{sift_rs_colb_budget, sift_rs_colb_segs_bound};
use crate::common::check_host_st;
use crate::keycols::point_auto::sift_rs_col_build_gap;
use crate::leaf::pg;
use crate::root::c_logic_exports::{sift_rs_col_merge_slice_room, sift_rs_col_par_participants};
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, f1_limit_get, index_close, index_open, opt_str, palloc_cur,
    pg_error, rel_meta_info,
};
use crate::root::rowkey::sift_col_track_on;
use crate::store::freelist_ops::sift_rs_f1_alloc_extent;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostRel, HostSnap, PgIndexInfo, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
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
pub(crate) unsafe fn colp_part(
    parts: *mut u8,
    segcap: c_int,
    slot: c_int,
) -> (*mut c_int, *mut SiftSegEntry) {
    unsafe {
        let base = parts.add((slot as usize) * colp_part_size(segcap));
        let seg_off = maxalign(size_of::<c_int>());
        (base.cast::<c_int>(), base.add(seg_off).cast())
    }
}
pub(crate) unsafe fn colp_collect(
    parts: *mut u8,
    segcap: c_int,
    nslots: c_int,
) -> Result<(*mut SiftSegEntry, c_int), SiftError> {
    unsafe {
        let mut total = 0i32;
        for slot in 0..nslots {
            let (ns, _) = colp_part(parts, segcap, slot);
            total += *ns;
        }
        if total > SIFT_DIR_WIDE_MAX_I32 {
            return (pg_error(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                &format!("sift_col build needs more than {SIFT_DIR_WIDE_MAX_I32} segments"),
                None,
                Some("Raise maintenance_work_mem: each segment holds up to half of it."),
            ))
            .map(|()| (ptr::null_mut(), 0));
        }
        let segs = (palloc_cur((total.max(1) as usize) * size_of::<SiftSegEntry>(), false)?)
            .cast::<SiftSegEntry>();
        let mut pos = 0usize;
        for slot in 0..nslots {
            let (ns_p, src) = colp_part(parts, segcap, slot);
            let ns = (*ns_p) as usize;
            ptr::copy_nonoverlapping(src, segs.add(pos), ns);
            pos += ns;
        }
        Ok((segs, total))
    }
}
pub(crate) unsafe fn colp_gate_init(g: *mut c_void) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 5, i32s_2: 0, p0: g);
    unsafe { r.try_call() }
}
pub(crate) unsafe fn colp_gate_open(g: *mut c_void) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 5, i32s_2: 1, p0: g);
    unsafe { r.try_call() }
}
pub(crate) unsafe fn colp_gate_await(g: *mut c_void) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 5, i32s_2: 2, p0: g);
    unsafe { r.try_call() }
}
pub(crate) unsafe fn colp_gate_counts(g: *mut c_void) -> (f64, f64) {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 5, i32s_2: 4, p0: g);
    let _ = unsafe { r.try_call() };
    (r.f64s_0, r.f64s_1)
}
unsafe fn colp_finish_part(
    b: Box<ColBuild>,
    wt: *mut c_void,
    gate: *mut c_void,
    reltuples: f64,
) -> Result<(), SiftError> {
    unsafe {
        pg_wt_finish(wt.cast())?;
        let indexed = b.indexed;
        let _r =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 5, i32s_2: 3, p0: gate, f64s_0: reltuples, f64s_1: indexed).try_run()?
    ;
        colb_free(b);
        Ok(())
    }
}
unsafe fn participate(
    sh: *mut c_void,
    parts: *mut u8,
    slot: c_int,
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    snapshot: *mut HostSnap,
) -> Result<(), SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0: sh).try_run()?;
        let (nblocks, nsbs, budget, segcap, nlaunched, is_conc) = (
            rs.u32s_0,
            rs.u32s_1,
            rs.u64s_0 as usize,
            rs.i32s_3,
            rs.i32s_4,
            rs.b3,
        );
        let (next_p, scan_p, gate_p) = (rs.p1, rs.p2, rs.p3);
        let (part_nsegs, part_segs) = colp_part(parts, segcap, slot);
        let wt = pg_wt_begin(index, SIFT_WRITE_SHARED)?;
        let mut b = colb_begin(ColbBeginArgs {
            index,
            wt,
            budget,
            segs: part_segs,
            segcap,
            shared: true,
            nslots: nlaunched + 1,
            scopes: !is_conc,
        })?;
        let run_res = (|| -> Result<f64, SiftError> {
            colb_scan_watch(scan_p);
            let (mut reltuples, mut sb) = (0.0f64, slot as u32);
            while sb < nsbs {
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
                reltuples += colb_scan_sb(&mut b, heap, info, snapshot, sb, nblocks)?;
                let rf = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 2, p0: next_p)
                    .try_run()?;
                sb = rf.u32s_0;
            }
            let ns = colb_end(&mut b)?;
            *part_nsegs = ns;
            Ok(reltuples)
        })();
        colb_scan_watch(ptr::null_mut());
        let reltuples = run_res?;
        colp_finish_part(b, wt, gate_p.cast(), reltuples)
    }
}
unsafe fn merge_slices(
    sh: *mut c_void,
    out: *mut SiftSegEntry,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 1, p0: sh).try_run()?;
        let (n, nslices, npart, nmax) = (rs.i32s_3, rs.i32s_4, rs.i32s_5, rs.u64s_0 as i32);
        let (next_p, in_p) = (rs.p1, rs.p2);
        loop {
            let rf =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 2, p0: next_p).try_run()?;
            let i = rf.u32s_0;
            if i >= nslices as u32 {
                break;
            }
            let dst = out.add((i as usize) * (nmax as usize));
            pg::col_merge_slice(
                index.cast(),
                in_p.cast(),
                n,
                i,
                nslices,
                npart,
                nmax,
                dst.cast(),
            )?;
        }
        Ok(())
    }
}
unsafe fn colp_merge_impl(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    nworkers: c_int,
    nslices: c_int,
    start: i64,
    partitions: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let rent = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 0, b0: false).try_run()?;
        let ldr = rent.p0;
        let rwb = (pg::col_merge_writer_budget(nworkers + 1))?;
        let nmax = sift_rs_col_merge_slice_room(
            opt_slice(in_segs, n.max(0) as usize),
            rwb,
            nslices,
            SIFT_DIR_WIDE_MAX_I32 as u64,
        );
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let sh_sz = rsz.u64s_2 as usize + (n as usize) * size_of::<SiftSegEntry>();
        let out_sz = (nslices as usize) * (nmax as usize) * size_of::<SiftSegEntry>();
        let rsup =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 1, p0: ldr, p1: c"sift_col_merge_worker".as_ptr().cast_mut(), i32s_2: nworkers, u64s_0: sh_sz as u64, u64s_1: out_sz as u64, b1: false).try_run()?
    ;
        if !rsup.b0 {
            return Ok(false);
        }
        let (sh, out) = (rsup.p3, rsup.p4.cast::<SiftSegEntry>());
        let im = rel_meta_info(index)?;
        let rinit =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 1, p0: sh, u32s_0: im.oid, i32s_3: n, i32s_4: nslices, i32s_5: nworkers + 1, u64s_0: nmax as u64, b0: true).try_run()?
    ;
        let (next_p, in_dst) = (rinit.p1, rinit.p2.cast::<SiftSegEntry>());
        let mut rna =
            pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 0, p0: next_p, u32s_0: 0);
        rna.try_call()?;
        ptr::copy_nonoverlapping(in_segs, in_dst, n as usize);
        ptr::write_bytes(out.cast::<u8>(), 0, out_sz);
        let mut rln =
            pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 2, p0: ldr, p1: index, i32s_2: nworkers);
        rln.try_call()?;
        if !rln.b0 {
            return Ok(false);
        }
        merge_slices(sh.cast(), out, index)?;
        let _rw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0: ldr, b0: true).try_run()?;
        let made = palloc_cur(out_sz.max(1), false)?.cast::<SiftSegEntry>();
        let mut nout = 0i32;
        for i in 0..(nslices as usize * nmax as usize) {
            let e = *out.add(i);
            if e.ndocs > 0 {
                *made.add(nout as usize) = e;
                nout += 1;
            }
        }
        let _rend = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0: ldr, b0: false).try_run()?;
        (pg::col_merge_switch(
            index.cast(),
            in_segs.cast_mut().cast(),
            n,
            made.cast(),
            nout,
            start,
            if partitions { nout } else { 0 },
        ))?;
        Ok(true)
    }
}
pub(crate) unsafe fn sift_colp_build_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let max_w = f1_limit_get(c"par_build_workers".as_ptr(), PAR_MAX_WORKERS) as i32;
        let rii = pg::ii_broken_hot_chain(info, false, false);
        let is_conc = rii.0;
        let mut nworkers = rii.2.min(max_w);
        let cr = col_rel_info(index, ptr::null_mut())?;
        #[cfg(feature = "testing")]
        let par_always = crate::build::SIFT_TEST_COL_PARALLEL_ALWAYS.load(Ordering::Relaxed);
        #[cfg(not(feature = "testing"))]
        let par_always = false;
        if cr.key_cut && !par_always {
            return Ok(ptr::null_mut());
        }
        let rpw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 4, p0: heap).try_run()?;
        if rpw.i32s_3 < 0 {
            let limit = f1_limit_get(c"par_build_rows".as_ptr(), PAR_BUILD_ROWS);
            let rest = pg::scan_table_relation_estimate_size(heap)?;
            let tuples = rest.1;
            let env = build_env_info();
            if limit != PAR_BUILD_ROWS || env.min_parallel_table_scan_size < 1024 {
                let scale = (f64::from(env.min_parallel_table_scan_size) / 1024.0).min(1.0);
                let cap = (tuples / (limit as f64 * scale)).min(f64::from(max_w)) as i32 - 1;
                nworkers = nworkers.min(cap);
            } else {
                let im = rel_meta_info(index)?;
                let pt = opt_str(index, 1);
                let has_pt = !pt.is_null() && *pt != 0;
                nworkers =
                    sift_rs_col_par_participants(tuples, im.natts, has_pt, nworkers.min(max_w) + 1)
                        - 1;
            }
        }
        if nworkers < 1 {
            return Ok(ptr::null_mut());
        }
        let rent = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 0, b0: is_conc).try_run()?;
        let ldr = rent.p0;
        let nblocks = pg_rel_nblocks(heap)?;
        let nsbs = ((u64::from(nblocks) + u64::from(SIFT_SB_PAGES) - 1) >> SIFT_SB_SHIFT) as u32;
        let segcap = sift_rs_colb_segs_bound(index, nsbs);
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let parts_sz = colp_part_size(segcap) * (nworkers as usize + 1);
        let rsup = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 1, p0: ldr, p1: c"sift_col_build_worker".as_ptr().cast_mut(), i32s_2: nworkers, u64s_0: rsz.u64s_1, u64s_1: parts_sz as u64, b1: is_conc);
        let Some((sh, parts, ldr_snap)) = setup_build(rsup)? else {
            return Ok(ptr::null_mut());
        };
        let im = rel_meta_info(index)?;
        let rinit =
        pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0: sh, u32s_0: im.indrelid, u32s_1: im.oid, u32s_2: nblocks, u32s_3: nsbs, i32s_3: nworkers + 1, i32s_4: segcap, u64s_0:  sift_rs_colb_budget(nworkers + 1)  as u64, b0: true, b1: is_conc).try_run()?
    ;
        let (next_p, scan_p, gate_p) = (rinit.p1, rinit.p2, rinit.p3);
        {
            colp_gate_init(gate_p.cast())?;
            let mut rna =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 0, p0: next_p, u32s_0: 0);
            rna.try_call()?;
        }
        let Some(nlaunched) = launch_build(ldr, index, nworkers)? else {
            return Ok(ptr::null_mut());
        };
        let mut eb = SiftErrBuf::default();
        let gapn = if nlaunched > 0 {
            let mut g = 0u32;
            (sift_rs_col_build_gap(heap, index, &mut g))?;
            g
        } else {
            0
        };
        #[cfg(feature = "testing")]
        let gapn = {
            let ov = crate::build::SIFT_TEST_COL_GAP_BLOCKS.load(Ordering::Relaxed);
            if ov >= 0 { ov as u32 } else { gapn }
        };
        let mut gap = 0u32;
        if gapn > 0 {
            check_host_st(
                crate::guard::run_ffi(&mut eb, || {
                    sift_rs_f1_alloc_extent(index, gapn, SIFT_PT_FREE, 0, ptr::null_mut(), &mut gap)
                }),
                &eb,
            )?;
        }
        let eff_budget = sift_rs_colb_budget(nlaunched + 1);
        let mut rset = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0: sh, u32s_2: gap, u32s_3: gapn, i32s_3: nlaunched, u64s_0: eff_budget as u64, b2: true);
        {
            rset.try_call()?;
            let _rnw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 1, p0: next_p, u32s_0: (nlaunched + 1) as u32).try_run()?;
            colp_gate_open(gate_p.cast())?;
            pg_build_heap_total(heap)?;
            pg_progress_update(PROGRESS_SCAN_BLOCKS_TOTAL, i64::from(nblocks));
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN);
            participate(sh, parts, nlaunched, heap, index, info, ldr_snap.cast())?;
            let _rw =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0: ldr, b0: true).try_run()?;
            colb_scan_report(index, scan_p)?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE);
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
        }
        let (heap_tuples, index_tuples) = colp_gate_counts(gate_p.cast());
        #[cfg(feature = "testing")]
        sift_test_col_workers.store(nlaunched, Ordering::Relaxed);
        let (segs, nsegs) = colp_collect(parts, segcap, nlaunched + 1)?;
        let nmerge = if is_conc { 0 } else { nlaunched };
        let _rend = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0: ldr, b0: false).try_run()?;
        let stamped = !is_conc && sift_col_track_on(index);
        sift_rs_colb_publish(index, segs, nsegs, stamped)?;
        crate::maint::sql_worker::build_merge_impl(index, gap, gapn, nmerge)?;
        build_result(heap_tuples, index_tuples)
    }
}
pub unsafe extern "C" fn sift_colp_merge(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    nworkers: c_int,
    nslices: c_int,
    start: i64,
    partitions: bool,
) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            out = colp_merge_impl(index, in_segs, n, nworkers, nslices, start, partitions)?;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_col_merge_worker(_seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        run_worker(toc, |rwb| {
            merge_slices(rwb.p2, rwb.p3.cast(), rwb.p5.cast())
        })
    }
}
pub unsafe extern "C" fn sift_rs_col_build_worker(_seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        run_worker(toc, |rwb| {
            let rs =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 0, p0: rwb.p2).try_run()?;
            colp_gate_await(rs.p3.cast())?;
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN)?;
            participate(
                rwb.p2,
                rwb.p3.cast(),
                rwb.i32s_2,
                rwb.p4.cast(),
                rwb.p5.cast(),
                rwb.p6,
                rwb.p7.cast(),
            )
        })
    }
}
unsafe fn bt_range_of(sh: *mut c_void, i: u32) -> Result<BtRange, SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0: sh).try_run()?;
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
            unit_limit: if i < nbound + 1 {
                *ubase.add(i as usize + 1)
            } else {
                0
            },
        })
    }
}
pub(crate) unsafe fn bt_participate(
    sh: *mut c_void,
    parts: *mut u8,
    slot: c_int,
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    snap: *mut HostSnap,
) -> Result<(), SiftError> {
    unsafe {
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0: sh).try_run()?;
        let (btree, budget, segcap, nslots, nranges) = (
            rs.u32s_2,
            rs.u64s_0 as usize,
            rs.i32s_3,
            rs.i32s_4,
            rs.u64s_1 as u32,
        );
        let (next_p, scan_p, gate_p) = (rs.p1, rs.p2, rs.p3);
        let (part_nsegs, part_segs) = colp_part(parts, segcap, slot);
        let wt = pg_wt_begin(index, SIFT_WRITE_SHARED)?;
        let mut b = colb_begin(ColbBeginArgs {
            index,
            wt,
            budget,
            segs: part_segs,
            segcap,
            shared: true,
            nslots,
            scopes: false,
        })?;
        let mut mt = SiftMemTrackerC::default();
        pg_mem_init_sub(&mut mt, c"col_build", b.cxt, pg_mem_budget(nslots))?;
        let run_res = (|| -> Result<f64, SiftError> {
            colb_scan_watch(scan_p);
            let mut reltuples = 0.0f64;
            loop {
                let rf = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 2, p0: next_p)
                    .try_run()?;
                let i = rf.u32s_0;
                if i >= nranges {
                    break;
                }
                let rg = bt_range_of(sh, i)?;
                reltuples += colb_btree_scan(&mut b, heap, info, snap, btree, Some(&rg))?;
                pg_mem_assert_within(&mut mt)?;
            }
            let ns = colb_end(&mut b)?;
            *part_nsegs = ns;
            Ok(reltuples)
        })();
        colb_scan_watch(ptr::null_mut());
        let reltuples = run_res?;
        colp_finish_part(b, wt, gate_p.cast(), reltuples)
    }
}
pub(crate) unsafe fn colb_btree_build_par(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    plan: &BtPlan,
    nworkers: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let bt = index_open(plan.btree, ACCESS_SHARE_LOCK)?;
        let mut rtd = pg_leaf!(RootDescriptor; i32s_0: 1, p0: bt);
        let td_res = rtd.try_call();
        let _ = index_close(bt, NO_LOCK);
        td_res?;
        let (attlen, attbyval) = (rtd.i32s_3, rtd.b3);
        if plan.bound.len() < 2 {
            return Ok(ptr::null_mut());
        }
        let mut kb = 0usize;
        for bd in &plan.bound {
            let re = (pg::datum_estimate_space(bd.key as u64, attbyval, attlen))?;
            kb += re.0 as usize;
        }
        let nblks = pg_rel_nblocks(heap)?;
        let nsbs = ((u64::from(nblks) + u64::from(SIFT_SB_PAGES) - 1) >> SIFT_SB_SHIFT) as u32;
        let segcap = sift_rs_colb_segs_bound(index, nsbs);
        let rii = pg::ii_broken_hot_chain(info, false, false);
        let is_conc = rii.0;
        let snap = if is_conc {
            ptr::null_mut()
        } else {
            let rsn = pg::scan_register_snapshot(false)?;
            rsn
        };
        let mut rent = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 0, b0: is_conc);
        rent.try_call()?;
        let ldr = rent.p0;
        let mut rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7);
        rsz.try_call()?;
        let sh_sz = rsz.u64s_0 as usize + kb;
        let parts_sz = colp_part_size(segcap) * (nworkers as usize + 1);
        let rsup = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 1, p0: ldr, p1: c"sift_col_btree_worker".as_ptr().cast_mut(), p2: snap, i32s_2: nworkers, u64s_0: sh_sz as u64, u64s_1: parts_sz as u64, b1: true);
        let Some((sh, parts, ldr_snap)) = setup_build(rsup)? else {
            return Ok(ptr::null_mut());
        };
        let hm = rel_meta_info(heap)?;
        let im = rel_meta_info(index)?;
        let nb = plan.bound.len().min((nworkers as usize + 1) * 4 - 1);
        let mut rinit = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0: sh, u32s_0: hm.oid, u32s_1: im.oid, u32s_2: plan.btree, b0: true, b1: is_conc, u64s_0: ( sift_rs_colb_budget(nworkers + 1) ) as u64, i32s_3: segcap, i32s_4: nworkers + 1, i32s_5: (nb + 2) as i32, u64s_1: nb as u64);
        rinit.try_call()?;
        let (next_p, scan_p, gate_p) = (rinit.p1, rinit.p2, rinit.p3);
        let ubase = rinit.p4.cast::<u32>();
        let mut kp = rinit.p5;
        {
            colp_gate_init(gate_p.cast())?;
            let mut rna =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 0, p0: next_p, u32s_0: 0);
            rna.try_call()?;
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
        let _ = pg::ii_broken_hot_chain(info, false, true);
        let Some(nlaunched) = launch_build(ldr, index, nworkers)? else {
            return Ok(ptr::null_mut());
        };
        let mut rset = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0: sh, i32s_3: nlaunched, b2: true);
        {
            rset.try_call()?;
            colp_gate_open(gate_p.cast())?;
            pg_build_heap_total(heap)?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN);
            bt_participate(sh, parts, nlaunched, heap, index, info, ldr_snap.cast())?;
            let mut rw = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0: ldr, b0: true);
            rw.try_call()?;
            colb_scan_report(index, scan_p)?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE);
        }
        let (heap_tuples, index_tuples) = colp_gate_counts(gate_p.cast());
        #[cfg(feature = "testing")]
        sift_test_col_workers.store(nlaunched, Ordering::Relaxed);
        let (segs, nsegs) = colp_collect(parts, segcap, nlaunched + 1)?;
        let mut rend = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 3, p0: ldr, b0: false);
        rend.try_call()?;
        let stamped = !is_conc && sift_col_track_on(index);
        sift_rs_colb_publish(index, segs, nsegs, stamped)?;
        build_result(heap_tuples, index_tuples)
    }
}
pub(crate) unsafe fn sift_r3_bld_btree_worker_exec(
    _seg: *mut c_void,
    toc: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let mut wbuf = vec![0u8; rsz.u64s_3 as usize];
        let mut rwb = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 4, p0: wbuf.as_mut_ptr(), p1: toc, b0: true);
        rwb.try_call()?;
        let (sh, parts, heap, index, info, snap, wnum) = (
            rwb.p2,
            rwb.p3.cast::<u8>(),
            rwb.p4,
            rwb.p5,
            rwb.p6,
            rwb.p7,
            rwb.i32s_2,
        );
        let rs = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 8, i32s_2: 2, p0: sh).try_run()?;
        {
            colp_gate_await(rs.p3.cast())?;
            bt_participate(
                sh,
                parts,
                wnum,
                heap.cast(),
                index.cast(),
                info,
                snap.cast(),
            )?;
            let mut rwe =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 4, p0: wbuf.as_mut_ptr(), b0: false);
            rwe.try_call()?;
        }
        Ok(())
    }
}
unsafe fn run_worker(
    toc: *mut c_void,
    work: impl FnOnce(&ParallelWorker) -> Result<(), SiftError>,
) {
    unsafe {
        pg_global::result(|| {
            let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
            let mut wbuf = vec![0u8; rsz.u64s_3 as usize];
            let rwb = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 4, p0: wbuf.as_mut_ptr(), p1: toc, b0: true).try_run()?;
            work(&rwb)?;
            let mut rwe =
                pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 4, p0: wbuf.as_mut_ptr(), b0: false);
            rwe.try_call()
        });
    }
}
fn setup_build(
    mut rsup: ParallelWorker,
) -> Result<Option<(*mut c_void, *mut u8, *mut c_void)>, SiftError> {
    unsafe { rsup.try_call()? };
    Ok(rsup.b0.then_some((rsup.p3.cast(), rsup.p4.cast(), rsup.p5)))
}
unsafe fn launch_build(
    ldr: *mut c_void,
    index: *mut HostRel,
    nworkers: i32,
) -> Result<Option<i32>, SiftError> {
    unsafe {
        let mut rln =
            pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 2, p0: ldr, p1: index, i32s_2: nworkers);
        rln.try_call()?;
        if !rln.b0 {
            return Ok(None);
        }
        let nlaunched = rln.i32s_3;
        sift_rs_colb_init_meta(index, false)?;
        Ok(Some(nlaunched))
    }
}
fn build_result(heap_tuples: f64, index_tuples: f64) -> Result<*mut c_void, SiftError> {
    let rres = unsafe { pg::build_alloc(heap_tuples, index_tuples) }?;
    Ok(rres.cast())
}
