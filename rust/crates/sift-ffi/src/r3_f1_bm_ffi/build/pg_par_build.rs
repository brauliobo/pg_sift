//! `SIFT_HOST_TRY`-guarded Format 1 parallel index build and parallel merge
//! workers (`src/host_pg/f1_leaf_a2.c` op 0 + `f1_leaf_a1.c` op 2).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::pg_btree_ops::{BtPlan, BtRange, colb_btree_scan};
use crate::r3_f1_bm_ffi::build::pg_build_ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, PROGRESS_SCAN_BLOCKS_TOTAL, SIFT_COL_PHASE_SCAN,
    SIFT_COL_PHASE_WRITE, SIFT_DIR_WIDE_MAX_I32, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    SIFT_TEST_PHASE_COL_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_WRITE_SHARED,
    build_env_info, col_rel_info, colb_scan_report, colb_scan_watch, pg_build_heap_total,
    pg_mem_assert_within, pg_mem_budget, pg_mem_init_sub, pg_progress_update, pg_rel_nblocks,
    pg_test_phase_wait, pg_wt_begin, pg_wt_finish,
};
use crate::r3_f1_bm_ffi::build::pg_build_run::{colb_begin, colb_end, colb_free, colb_scan_sb};
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::r3_f1_bm_ffi::build::run::{sift_rs_colb_budget, sift_rs_colb_segs_bound};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::keycols::point_auto::sift_rs_col_build_gap;
use crate::r3_f1_bm_ffi::maint::ops::sift_rs_col_build_merge;
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_INTERNAL_ERROR, ERRCODE_PROGRAM_LIMIT_EXCEEDED, SiftF1APgReq, f1a2_try, pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, f1_limit_get, index_close, index_open, opt_str, palloc_cur,
    pg_error, rel_meta_info,
};
use crate::r3_f1_bm_ffi::root::c_logic_ffi::{
    sift_rs_col_merge_slice_room, sift_rs_col_par_participants,
};
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on;
use crate::r3_f1_ct_ffi::core_freelist_ops::sift_rs_f1_alloc_extent;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use sift_abi::SiftStatus;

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
    let base = unsafe { parts.add((slot as usize) * colp_part_size(segcap)) };
    let seg_off = maxalign(size_of::<c_int>());
    (base.cast::<c_int>(), unsafe { base.add(seg_off).cast() })
}

pub(crate) unsafe fn colp_collect(
    parts: *mut u8,
    segcap: c_int,
    nslots: c_int,
) -> Result<(*mut SiftSegEntry, c_int), SiftError> {
    let mut total = 0i32;
    for slot in 0..nslots {
        let (ns, _) = unsafe { colp_part(parts, segcap, slot) };
        total += unsafe { *ns };
    }
    if total > SIFT_DIR_WIDE_MAX_I32 {
        return unsafe {
            pg_error(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                &format!("sift_col build needs more than {SIFT_DIR_WIDE_MAX_I32} segments"),
                None,
                Some("Raise maintenance_work_mem: each segment holds up to half of it."),
            )
        }
        .map(|()| (ptr::null_mut(), 0));
    }
    let segs = unsafe { palloc_cur((total.max(1) as usize) * size_of::<SiftSegEntry>(), false)? }
        .cast::<SiftSegEntry>();
    let mut pos = 0usize;
    for slot in 0..nslots {
        let (ns_p, src) = unsafe { colp_part(parts, segcap, slot) };
        let ns = unsafe { *ns_p } as usize;
        unsafe { ptr::copy_nonoverlapping(src, segs.add(pos), ns) };
        pos += ns;
    }
    Ok((segs, total))
}

pub(crate) unsafe fn colp_gate_init(g: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 5).i(2, 0).p(0, g);
    unsafe { f1a2_try(0, &mut r) }
}

pub(crate) unsafe fn colp_gate_open(g: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 5).i(2, 1).p(0, g);
    unsafe { f1a2_try(0, &mut r) }
}

pub(crate) unsafe fn colp_gate_await(g: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 5).i(2, 2).p(0, g);
    unsafe { f1a2_try(0, &mut r) }
}

pub(crate) unsafe fn colp_gate_counts(g: *mut c_void) -> (f64, f64) {
    let mut r = SiftF1APgReq::sub(0).i(1, 5).i(2, 4).p(0, g);
    let _ = unsafe { f1a2_try(0, &mut r) };
    (r.f64s[0], r.f64s[1])
}

pub(crate) unsafe fn colp_finish_part(
    b: Box<ColBuild>,
    wt: *mut c_void,
    gate: *mut c_void,
    reltuples: f64,
) -> Result<(), SiftError> {
    unsafe { pg_wt_finish(wt)? };
    let indexed = b.indexed;
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 5)
        .i(2, 3)
        .p(0, gate)
        .f64v(0, reltuples)
        .f64v(1, indexed);
    unsafe { f1a2_try(0, &mut r)? };
    unsafe { colb_free(b) };
    Ok(())
}

unsafe fn participate(
    sh: *mut c_void,
    parts: *mut u8,
    slot: c_int,
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    snapshot: *mut c_void,
) -> Result<(), SiftError> {
    let mut rs = SiftF1APgReq::sub(0).i(1, 8).i(2, 0).p(0, sh);
    unsafe { f1a2_try(0, &mut rs)? };
    let (nblocks, nsbs, budget, segcap, nlaunched, is_conc) = (
        rs.u32s[0],
        rs.u32s[1],
        rs.u64s[0] as usize,
        rs.i32s[3],
        rs.i32s[4],
        rs.b[3],
    );
    let (next_p, scan_p, gate_p) = (rs.p[1], rs.p[2], rs.p[3]);
    let (part_nsegs, part_segs) = unsafe { colp_part(parts, segcap, slot) };
    let wt = unsafe { pg_wt_begin(index, SIFT_WRITE_SHARED)? };
    let mut b = unsafe {
        colb_begin(
            index,
            wt,
            budget,
            part_segs,
            segcap,
            true,
            nlaunched + 1,
            !is_conc,
        )?
    };
    let run_res = (|| -> Result<f64, SiftError> {
        unsafe { colb_scan_watch(scan_p) };
        let mut reltuples = 0.0f64;
        let mut sb = slot as u32;
        while sb < nsbs {
            #[cfg(feature = "testing")]
            if crate::r3_f1_bm_ffi::build::sift_test_col_fail_sb.load(Ordering::Relaxed)
                == (sb + 1) as i32
            {
                return unsafe {
                    pg_error(
                        ERRCODE_INTERNAL_ERROR,
                        &format!("sift test: the participant of superblock {sb} fails"),
                        None,
                        None,
                    )
                }
                .map(|()| 0.0);
            }
            reltuples += unsafe { colb_scan_sb(&mut b, heap, info, snapshot, sb, nblocks)? };
            let mut rf = SiftF1APgReq::sub(0).i(1, 6).i(2, 2).p(0, next_p);
            unsafe { f1a2_try(0, &mut rf)? };
            sb = rf.u32s[0];
        }
        let ns = unsafe { colb_end(&mut b)? };
        unsafe { *part_nsegs = ns };
        Ok(reltuples)
    })();
    unsafe { colb_scan_watch(ptr::null_mut()) };
    let reltuples = run_res?;
    unsafe { colp_finish_part(b, wt, gate_p, reltuples) }
}

unsafe fn merge_slices(
    sh: *mut c_void,
    out: *mut SiftSegEntry,
    index: *mut c_void,
) -> Result<(), SiftError> {
    let mut rs = SiftF1APgReq::sub(0).i(1, 8).i(2, 1).p(0, sh);
    unsafe { f1a2_try(0, &mut rs)? };
    let (n, nslices, npart, nmax) = (rs.i32s[3], rs.i32s[4], rs.i32s[5], rs.u64s[0] as c_int);
    let (next_p, in_p) = (rs.p[1], rs.p[2]);
    loop {
        let mut rf = SiftF1APgReq::sub(0).i(1, 6).i(2, 2).p(0, next_p);
        unsafe { f1a2_try(0, &mut rf)? };
        let i = rf.u32s[0];
        if i >= nslices as u32 {
            break;
        }
        let dst = unsafe { out.add((i as usize) * (nmax as usize)) };
        let mut rms = SiftF1APgReq::sub(0)
            .i(1, 3)
            .p(0, index)
            .p(1, in_p)
            .p(2, dst.cast())
            .i(2, n)
            .u(0, i)
            .i(3, nslices)
            .i(4, npart)
            .i(5, nmax)
            .b(0, true);
        unsafe { call1(2, &mut rms)? };
    }
    Ok(())
}

unsafe fn colp_merge_impl(
    index: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    nworkers: c_int,
    nslices: c_int,
    start: i64,
    partitions: bool,
) -> Result<bool, SiftError> {
    let mut rent = SiftF1APgReq::sub(0).i(1, 0).b(0, false);
    unsafe { f1a2_try(0, &mut rent)? };
    let ldr = rent.p[0];
    let mut rwb = SiftF1APgReq::sub(0).i(1, 4).i(2, nworkers + 1).b(0, true);
    unsafe { call1(2, &mut rwb)? };
    let nmax = unsafe {
        sift_rs_col_merge_slice_room(
            in_segs,
            n,
            rwb.u64s[0],
            nslices,
            SIFT_DIR_WIDE_MAX_I32 as u64,
        )
    };
    let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
    unsafe { f1a2_try(0, &mut rsz)? };
    let sh_sz = rsz.u64s[2] as usize + (n as usize) * size_of::<SiftSegEntry>();
    let out_sz = (nslices as usize) * (nmax as usize) * size_of::<SiftSegEntry>();
    let mut rsup = SiftF1APgReq::sub(0)
        .i(1, 1)
        .p(0, ldr)
        .p(1, c"sift_col_merge_worker".as_ptr().cast_mut().cast())
        .i(2, nworkers)
        .u64v(0, sh_sz as u64)
        .u64v(1, out_sz as u64)
        .b(1, false);
    unsafe { f1a2_try(0, &mut rsup)? };
    if !rsup.b[0] {
        return Ok(false);
    }
    let (sh, out) = (rsup.p[3], rsup.p[4].cast::<SiftSegEntry>());
    let im = unsafe { rel_meta_info(index)? };
    let mut rinit = SiftF1APgReq::sub(0)
        .i(1, 8)
        .i(2, 1)
        .p(0, sh)
        .u(0, im.oid)
        .i(3, n)
        .i(4, nslices)
        .i(5, nworkers + 1)
        .u64v(0, nmax as u64)
        .b(0, true);
    unsafe { f1a2_try(0, &mut rinit)? };
    let (next_p, in_dst) = (rinit.p[1], rinit.p[2].cast::<SiftSegEntry>());
    let mut rna = SiftF1APgReq::sub(0).i(1, 6).i(2, 0).p(0, next_p).u(0, 0);
    unsafe {
        f1a2_try(0, &mut rna)?;
        ptr::copy_nonoverlapping(in_segs, in_dst, n as usize);
        ptr::write_bytes(out.cast::<u8>(), 0, out_sz);
    }
    let mut rln = SiftF1APgReq::sub(0)
        .i(1, 2)
        .p(0, ldr)
        .p(1, index)
        .i(2, nworkers);
    unsafe { f1a2_try(0, &mut rln)? };
    if !rln.b[0] {
        return Ok(false);
    }
    unsafe { merge_slices(sh, out, index)? };
    let mut rw = SiftF1APgReq::sub(0).i(1, 3).p(0, ldr).b(0, true);
    unsafe { f1a2_try(0, &mut rw)? };
    let made = unsafe { palloc_cur(out_sz.max(1), false)? }.cast::<SiftSegEntry>();
    let mut nout = 0i32;
    for i in 0..(nslices as usize * nmax as usize) {
        let e = unsafe { *out.add(i) };
        if e.ndocs > 0 {
            unsafe { *made.add(nout as usize) = e };
            nout += 1;
        }
    }
    let mut rend = SiftF1APgReq::sub(0).i(1, 3).p(0, ldr).b(0, false);
    unsafe { f1a2_try(0, &mut rend)? };
    let mut rsw = SiftF1APgReq::sub(0)
        .i(1, 3)
        .p(0, index)
        .p(1, in_segs.cast_mut().cast())
        .p(2, made.cast())
        .i(2, n)
        .i(3, nout)
        .i64v(0, start)
        .i(4, if partitions { nout } else { 0 })
        .b(0, false);
    unsafe { call1(2, &mut rsw)? };
    Ok(true)
}

pub(crate) unsafe fn sift_colp_build_impl(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let max_w = unsafe { f1_limit_get(c"par_build_workers".as_ptr(), PAR_MAX_WORKERS) } as c_int;
    let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
    unsafe { call1_infallible(2, &mut rii) };
    let is_conc = rii.b[0];
    let mut nworkers = rii.i32s[2].min(max_w);
    let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
    #[cfg(feature = "testing")]
    let par_always =
        crate::r3_f1_bm_ffi::build::sift_test_col_parallel_always.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let par_always = false;
    if cr.key_cut && !par_always {
        return Ok(ptr::null_mut());
    }
    let mut rpw = SiftF1APgReq::sub(0).i(1, 6).i(2, 4).p(0, heap);
    unsafe { f1a2_try(0, &mut rpw)? };
    if rpw.i32s[3] < 0 {
        let limit = unsafe { f1_limit_get(c"par_build_rows".as_ptr(), PAR_BUILD_ROWS) };
        let mut rest = SiftF1APgReq::sub(1).i(1, 2).p(0, heap);
        unsafe { call1(2, &mut rest)? };
        let tuples = rest.f64s[0];
        let env = unsafe { build_env_info() };
        if limit != PAR_BUILD_ROWS || env.min_parallel_table_scan_size < 1024 {
            let scale = (f64::from(env.min_parallel_table_scan_size) / 1024.0).min(1.0);
            let cap = (tuples / (limit as f64 * scale)).min(f64::from(max_w)) as c_int - 1;
            nworkers = nworkers.min(cap);
        } else {
            let im = unsafe { rel_meta_info(index)? };
            let pt = unsafe { opt_str(index, 1) };
            let has_pt = !pt.is_null() && unsafe { *pt != 0 };
            nworkers = unsafe {
                sift_rs_col_par_participants(tuples, im.natts, has_pt, nworkers.min(max_w) + 1)
            } - 1;
        }
    }
    if nworkers < 1 {
        return Ok(ptr::null_mut());
    }
    let mut rent = SiftF1APgReq::sub(0).i(1, 0).b(0, is_conc);
    unsafe { f1a2_try(0, &mut rent)? };
    let ldr = rent.p[0];
    let nblocks = unsafe { pg_rel_nblocks(heap)? };
    let nsbs = ((u64::from(nblocks) + u64::from(SIFT_SB_PAGES) - 1) >> SIFT_SB_SHIFT) as u32;
    let segcap = unsafe { sift_rs_colb_segs_bound(index, nsbs) };
    let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
    unsafe { f1a2_try(0, &mut rsz)? };
    let parts_sz = colp_part_size(segcap) * (nworkers as usize + 1);
    let mut rsup = SiftF1APgReq::sub(0)
        .i(1, 1)
        .p(0, ldr)
        .p(1, c"sift_col_build_worker".as_ptr().cast_mut().cast())
        .i(2, nworkers)
        .u64v(0, rsz.u64s[1])
        .u64v(1, parts_sz as u64)
        .b(1, is_conc);
    unsafe { f1a2_try(0, &mut rsup)? };
    if !rsup.b[0] {
        return Ok(ptr::null_mut());
    }
    let (sh, parts, ldr_snap) = (rsup.p[3], rsup.p[4].cast::<u8>(), rsup.p[5]);
    let im = unsafe { rel_meta_info(index)? };
    let mut rinit = SiftF1APgReq::sub(0)
        .i(1, 8)
        .i(2, 0)
        .p(0, sh)
        .u(0, im.indrelid)
        .u(1, im.oid)
        .u(2, nblocks)
        .u(3, nsbs)
        .i(3, nworkers + 1)
        .i(4, segcap)
        .u64v(0, unsafe { sift_rs_colb_budget(nworkers + 1) } as u64)
        .b(0, true)
        .b(1, is_conc);
    unsafe { f1a2_try(0, &mut rinit)? };
    let (next_p, scan_p, gate_p) = (rinit.p[1], rinit.p[2], rinit.p[3]);
    unsafe {
        colp_gate_init(gate_p)?;
        let mut rna = SiftF1APgReq::sub(0).i(1, 6).i(2, 0).p(0, next_p).u(0, 0);
        f1a2_try(0, &mut rna)?;
    }
    let mut rln = SiftF1APgReq::sub(0)
        .i(1, 2)
        .p(0, ldr)
        .p(1, index)
        .i(2, nworkers);
    unsafe { f1a2_try(0, &mut rln)? };
    if !rln.b[0] {
        return Ok(ptr::null_mut());
    }
    let nlaunched = rln.i32s[3];
    let mut eb = SiftErrBuf::zeroed();
    check_host_st(
        unsafe { sift_rs_colb_init_meta(index, false, &mut eb) },
        &eb,
    )?;
    let mut gapn = if nlaunched > 0 {
        let mut g = 0u32;
        check_host_st(
            unsafe { sift_rs_col_build_gap(heap, index, &mut g, &mut eb) },
            &eb,
        )?;
        g
    } else {
        0
    };
    #[cfg(feature = "testing")]
    {
        let ov = crate::r3_f1_bm_ffi::build::sift_test_col_gap_blocks.load(Ordering::Relaxed);
        if ov >= 0 {
            gapn = ov as u32;
        }
    }
    let mut gap = 0u32;
    if gapn > 0 {
        check_host_st(
            unsafe {
                sift_rs_f1_alloc_extent(
                    index,
                    gapn,
                    SIFT_PT_FREE,
                    0,
                    ptr::null_mut(),
                    &mut gap,
                    &mut eb,
                )
            },
            &eb,
        )?;
    }
    let eff_budget = unsafe { sift_rs_colb_budget(nlaunched + 1) };
    let mut rset = SiftF1APgReq::sub(0)
        .i(1, 8)
        .i(2, 0)
        .p(0, sh)
        .u(2, gap)
        .u(3, gapn)
        .i(3, nlaunched)
        .u64v(0, eff_budget as u64)
        .b(2, true);
    unsafe {
        f1a2_try(0, &mut rset)?;
        let mut rnw = SiftF1APgReq::sub(0)
            .i(1, 6)
            .i(2, 1)
            .p(0, next_p)
            .u(0, (nlaunched + 1) as u32);
        f1a2_try(0, &mut rnw)?;
        colp_gate_open(gate_p)?;
        pg_build_heap_total(heap)?;
        pg_progress_update(PROGRESS_SCAN_BLOCKS_TOTAL, i64::from(nblocks));
        pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN);
        participate(sh, parts, nlaunched, heap, index, info, ldr_snap)?;
        let mut rw = SiftF1APgReq::sub(0).i(1, 3).p(0, ldr).b(0, true);
        f1a2_try(0, &mut rw)?;
        colb_scan_report(index, scan_p)?;
        pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE);
        pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
    }
    let (heap_tuples, index_tuples) = unsafe { colp_gate_counts(gate_p) };
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_col_workers.store(nlaunched, Ordering::Relaxed)
    };
    let (segs, nsegs) = unsafe { colp_collect(parts, segcap, nlaunched + 1)? };
    let nmerge = if is_conc { 0 } else { nlaunched };
    let mut rend = SiftF1APgReq::sub(0).i(1, 3).p(0, ldr).b(0, false);
    unsafe { f1a2_try(0, &mut rend)? };
    let stamped = !is_conc && unsafe { sift_col_track_on(index) };
    check_host_st(
        unsafe { sift_rs_colb_publish(index, segs, nsegs, stamped, &mut eb) },
        &eb,
    )?;
    check_host_st(
        unsafe { sift_rs_col_build_merge(index, gap, gapn, nmerge, &mut eb) },
        &eb,
    )?;
    let mut rres = SiftF1APgReq::sub(2)
        .i(1, 4)
        .f64v(0, heap_tuples)
        .f64v(1, index_tuples);
    unsafe { call1(2, &mut rres)? };
    Ok(rres.p[0])
}

/// Public C entrypoint `sift_colp_merge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colp_merge(
    index: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    nworkers: c_int,
    nslices: c_int,
    start: i64,
    partitions: bool,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = colp_merge_impl(index, in_segs, n, nworkers, nslices, start, partitions)?;
                Ok(())
            })
        });
    }
    out
}

/// Public PG parallel worker entrypoint `sift_col_merge_worker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_merge_worker(_seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
                f1a2_try(0, &mut rsz)?;
                let mut wbuf = vec![0u8; rsz.u64s[3] as usize];
                let mut rwb = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .p(0, wbuf.as_mut_ptr().cast())
                    .p(1, toc)
                    .b(0, true);
                f1a2_try(0, &mut rwb)?;
                merge_slices(rwb.p[2], rwb.p[3].cast(), rwb.p[5])?;
                let mut rwe = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .p(0, wbuf.as_mut_ptr().cast())
                    .b(0, false);
                f1a2_try(0, &mut rwe)
            })
        });
    }
}

/// Public PG parallel worker entrypoint `sift_col_build_worker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_build_worker(_seg: *mut c_void, toc: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
                f1a2_try(0, &mut rsz)?;
                let mut wbuf = vec![0u8; rsz.u64s[3] as usize];
                let mut rwb = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .p(0, wbuf.as_mut_ptr().cast())
                    .p(1, toc)
                    .b(0, true);
                f1a2_try(0, &mut rwb)?;
                let mut rs = SiftF1APgReq::sub(0).i(1, 8).i(2, 0).p(0, rwb.p[2]);
                f1a2_try(0, &mut rs)?;
                colp_gate_await(rs.p[3])?;
                pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN)?;
                participate(
                    rwb.p[2],
                    rwb.p[3].cast(),
                    rwb.i32s[2],
                    rwb.p[4],
                    rwb.p[5],
                    rwb.p[6],
                    rwb.p[7],
                )?;
                let mut rwe = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .p(0, wbuf.as_mut_ptr().cast())
                    .b(0, false);
                f1a2_try(0, &mut rwe)
            })
        });
    }
}

unsafe fn bt_range_of(sh: *mut c_void, i: u32) -> Result<BtRange, SiftError> {
    let mut rs = SiftF1APgReq::sub(0).i(1, 8).i(2, 2).p(0, sh);
    unsafe { f1a2_try(0, &mut rs)? };
    let nbound = rs.u64s[2] as u32;
    let ubase = rs.p[4].cast::<u32>();
    let mut p = rs.p[5];
    let nulls = i == nbound + 1;
    let has_lo = !nulls && i >= 1;
    let has_hi = !nulls && i < nbound;
    let (mut lo, mut hi) = (0usize, 0usize);
    let lim = i.min(nbound.saturating_sub(1));
    if nbound > 0 {
        for k in 0..=lim {
            let mut rr = SiftF1APgReq::sub(1).i(1, 2).i(2, 2).p(0, p);
            unsafe { call1(3, &mut rr)? };
            p = rr.p[0];
            let key = rr.u64s[0] as usize;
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
        unit_base: unsafe { *ubase.add(i as usize) },
        unit_limit: if i < nbound + 1 {
            unsafe { *ubase.add(i as usize + 1) }
        } else {
            0
        },
    })
}

pub(crate) unsafe fn bt_participate(
    sh: *mut c_void,
    parts: *mut u8,
    slot: c_int,
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    snap: *mut c_void,
) -> Result<(), SiftError> {
    let mut rs = SiftF1APgReq::sub(0).i(1, 8).i(2, 2).p(0, sh);
    unsafe { f1a2_try(0, &mut rs)? };
    let (btree, budget, segcap, nslots, nranges) = (
        rs.u32s[2],
        rs.u64s[0] as usize,
        rs.i32s[3],
        rs.i32s[4],
        rs.u64s[1] as u32,
    );
    let (next_p, scan_p, gate_p) = (rs.p[1], rs.p[2], rs.p[3]);
    let (part_nsegs, part_segs) = unsafe { colp_part(parts, segcap, slot) };
    let wt = unsafe { pg_wt_begin(index, SIFT_WRITE_SHARED)? };
    let mut b = unsafe { colb_begin(index, wt, budget, part_segs, segcap, true, nslots, false)? };
    let mut mt = SiftMemTrackerC::default();
    unsafe { pg_mem_init_sub(&mut mt, c"col_build", b.cxt, pg_mem_budget(nslots))? };
    let run_res = (|| -> Result<f64, SiftError> {
        unsafe { colb_scan_watch(scan_p) };
        let mut reltuples = 0.0f64;
        loop {
            let mut rf = SiftF1APgReq::sub(0).i(1, 6).i(2, 2).p(0, next_p);
            unsafe { f1a2_try(0, &mut rf)? };
            let i = rf.u32s[0];
            if i >= nranges {
                break;
            }
            let rg = unsafe { bt_range_of(sh, i)? };
            reltuples += unsafe { colb_btree_scan(&mut b, heap, info, snap, btree, Some(&rg))? };
            unsafe { pg_mem_assert_within(&mut mt)? };
        }
        let ns = unsafe { colb_end(&mut b)? };
        unsafe { *part_nsegs = ns };
        Ok(reltuples)
    })();
    unsafe { colb_scan_watch(ptr::null_mut()) };
    let reltuples = run_res?;
    unsafe { colp_finish_part(b, wt, gate_p, reltuples) }
}

pub(crate) unsafe fn colb_btree_build_par(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    plan: &BtPlan,
    nworkers: c_int,
) -> Result<*mut c_void, SiftError> {
    let bt = unsafe { index_open(plan.btree, ACCESS_SHARE_LOCK)? };
    let mut rtd = SiftF1APgReq::sub(1).p(0, bt);
    let td_res = unsafe { call3(4, &mut rtd) };
    let _ = unsafe { index_close(bt, NO_LOCK) };
    td_res?;
    let (attlen, attbyval) = (rtd.i32s[3], rtd.b[3]);
    if plan.bound.len() < 2 {
        return Ok(ptr::null_mut());
    }
    let mut kb = 0usize;
    for bd in &plan.bound {
        let mut re = SiftF1APgReq::sub(1)
            .i(1, 2)
            .i(2, 0)
            .u64v(0, bd.key as u64)
            .b(0, attbyval)
            .i(3, attlen);
        unsafe { call1(3, &mut re)? };
        kb += re.u64s[1] as usize;
    }
    let nblks = unsafe { pg_rel_nblocks(heap)? };
    let nsbs = ((u64::from(nblks) + u64::from(SIFT_SB_PAGES) - 1) >> SIFT_SB_SHIFT) as u32;
    let segcap = unsafe { sift_rs_colb_segs_bound(index, nsbs) };
    let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
    unsafe { call1_infallible(2, &mut rii) };
    let is_conc = rii.b[0];
    let snap = if is_conc {
        ptr::null_mut()
    } else {
        let mut rsn = SiftF1APgReq::sub(1).i(1, 5).b(0, true).b(1, false);
        unsafe { call1(2, &mut rsn)? };
        rsn.p[1]
    };
    let mut rent = SiftF1APgReq::sub(0).i(1, 0).b(0, is_conc);
    unsafe { f1a2_try(0, &mut rent)? };
    let ldr = rent.p[0];
    let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
    unsafe { f1a2_try(0, &mut rsz)? };
    let sh_sz = rsz.u64s[0] as usize + kb;
    let parts_sz = colp_part_size(segcap) * (nworkers as usize + 1);
    let mut rsup = SiftF1APgReq::sub(0)
        .i(1, 1)
        .p(0, ldr)
        .p(1, c"sift_col_btree_worker".as_ptr().cast_mut().cast())
        .p(2, snap)
        .i(2, nworkers)
        .u64v(0, sh_sz as u64)
        .u64v(1, parts_sz as u64)
        .b(1, true);
    unsafe { f1a2_try(0, &mut rsup)? };
    if !rsup.b[0] {
        return Ok(ptr::null_mut());
    }
    let (sh, parts, ldr_snap) = (rsup.p[3], rsup.p[4].cast::<u8>(), rsup.p[5]);
    let hm = unsafe { rel_meta_info(heap)? };
    let im = unsafe { rel_meta_info(index)? };
    let nb = plan.bound.len().min((nworkers as usize + 1) * 4 - 1);
    let mut rinit = SiftF1APgReq::sub(0)
        .i(1, 8)
        .i(2, 2)
        .p(0, sh)
        .u(0, hm.oid)
        .u(1, im.oid)
        .u(2, plan.btree)
        .b(0, true)
        .b(1, is_conc)
        .u64v(0, unsafe { sift_rs_colb_budget(nworkers + 1) } as u64)
        .i(3, segcap)
        .i(4, nworkers + 1)
        .i(5, (nb + 2) as i32)
        .u64v(1, nb as u64);
    unsafe { f1a2_try(0, &mut rinit)? };
    let (next_p, scan_p, gate_p) = (rinit.p[1], rinit.p[2], rinit.p[3]);
    let ubase = rinit.p[4].cast::<u32>();
    let mut kp = rinit.p[5];
    unsafe {
        colp_gate_init(gate_p)?;
        let mut rna = SiftF1APgReq::sub(0).i(1, 6).i(2, 0).p(0, next_p).u(0, 0);
        f1a2_try(0, &mut rna)?;
        *ubase = 0;
        for k in 0..nb {
            let bd = &plan.bound[(k + 1) * plan.bound.len() / (nb + 1)];
            let mut rser = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 1)
                .p(0, kp)
                .u64v(0, bd.key as u64)
                .b(0, attbyval)
                .i(3, attlen);
            call1(3, &mut rser)?;
            kp = rser.p[0];
            *ubase.add(k + 1) = (bd.before / 32) as u32 + ((k + 1) as u32) * 1024;
        }
        *ubase.add(nb + 1) = (plan.entries / 32) as u32 + ((nb + 1) as u32) * 1024;
        *ubase.add(nb + 2) = 0;
    }
    let mut rbh = SiftF1APgReq::sub(2).i(1, 3).p(0, info).b(3, true);
    unsafe { call1_infallible(2, &mut rbh) };
    let mut rln = SiftF1APgReq::sub(0)
        .i(1, 2)
        .p(0, ldr)
        .p(1, index)
        .i(2, nworkers);
    unsafe { f1a2_try(0, &mut rln)? };
    if !rln.b[0] {
        return Ok(ptr::null_mut());
    }
    let nlaunched = rln.i32s[3];
    let mut eb = SiftErrBuf::zeroed();
    check_host_st(
        unsafe { sift_rs_colb_init_meta(index, false, &mut eb) },
        &eb,
    )?;
    let mut rset = SiftF1APgReq::sub(0)
        .i(1, 8)
        .i(2, 2)
        .p(0, sh)
        .i(3, nlaunched)
        .b(2, true);
    unsafe {
        f1a2_try(0, &mut rset)?;
        colp_gate_open(gate_p)?;
        pg_build_heap_total(heap)?;
        pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN);
        bt_participate(sh, parts, nlaunched, heap, index, info, ldr_snap)?;
        let mut rw = SiftF1APgReq::sub(0).i(1, 3).p(0, ldr).b(0, true);
        f1a2_try(0, &mut rw)?;
        colb_scan_report(index, scan_p)?;
        pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE);
    }
    let (heap_tuples, index_tuples) = unsafe { colp_gate_counts(gate_p) };
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_col_workers.store(nlaunched, Ordering::Relaxed)
    };
    let (segs, nsegs) = unsafe { colp_collect(parts, segcap, nlaunched + 1)? };
    let mut rend = SiftF1APgReq::sub(0).i(1, 3).p(0, ldr).b(0, false);
    unsafe { f1a2_try(0, &mut rend)? };
    let stamped = !is_conc && unsafe { sift_col_track_on(index) };
    check_host_st(
        unsafe { sift_rs_colb_publish(index, segs, nsegs, stamped, &mut eb) },
        &eb,
    )?;
    let mut rres = SiftF1APgReq::sub(2)
        .i(1, 4)
        .f64v(0, heap_tuples)
        .f64v(1, index_tuples);
    unsafe { call1(2, &mut rres)? };
    Ok(rres.p[0])
}

pub(crate) unsafe fn sift_r3_bld_btree_worker_exec(
    _seg: *mut c_void,
    toc: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
        unsafe { f1a2_try(0, &mut rsz)? };
        let mut wbuf = vec![0u8; rsz.u64s[3] as usize];
        let mut rwb = SiftF1APgReq::sub(0)
            .i(1, 4)
            .p(0, wbuf.as_mut_ptr().cast())
            .p(1, toc)
            .b(0, true);
        unsafe { f1a2_try(0, &mut rwb)? };
        let (sh, parts, heap, index, info, snap, wnum) = (
            rwb.p[2],
            rwb.p[3].cast::<u8>(),
            rwb.p[4],
            rwb.p[5],
            rwb.p[6],
            rwb.p[7],
            rwb.i32s[2],
        );
        let mut rs = SiftF1APgReq::sub(0).i(1, 8).i(2, 2).p(0, sh);
        unsafe { f1a2_try(0, &mut rs)? };
        unsafe {
            colp_gate_await(rs.p[3])?;
            bt_participate(sh, parts, wnum, heap, index, info, snap)?;
            let mut rwe = SiftF1APgReq::sub(0)
                .i(1, 4)
                .p(0, wbuf.as_mut_ptr().cast())
                .b(0, false);
            f1a2_try(0, &mut rwe)?;
        }
        Ok(())
    })();
    status_from_res(res, eb)
}
