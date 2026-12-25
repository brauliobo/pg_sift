//! Parallel BM25 build worker, run hand-over/shrinking, and unique partition
//! checking (split from `pg_a::build` to stay well under 1,000 LOC).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::SiftStatus;
use sift_bm25::merge_policy::{RunLimits, RunMetric};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_bm25_ffi::pg_a::build::{BuildCtx, build_begin, build_scan};
use crate::r3_bm25_ffi::pg_a::build_ranges::ranges_worker_impl;
use crate::r3_bm25_ffi::pg_a::build_runs::{
    build_group_docs, compute_group_ends, inv_empty_and_spill, run_metric_of, spill,
};
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aIndexInfo, bm25a_index_info, bm25a_mcxt_create_try, bm25a_mcxt_current,
    bm25a_mcxt_delete_try, bm25a_mem_sample, bm25a_testing_knob,
};
use crate::r3_bm25_ffi::pg_a::host_b::{
    Bm25aRunMeta, Bm25aSharedInfo, bm25a_build_home_init_try, bm25a_build_inv_park_unpark_free_try,
    bm25a_build_mem_tracker_try, bm25a_build_merge_limits, bm25a_build_par_add_counts,
    bm25a_build_par_hand_over_try, bm25a_build_run_meta, bm25a_build_shared_info,
    bm25a_build_shrink_runs_try, bm25a_build_unique_part_read_try,
    bm25a_build_unique_spool_export_try, bm25a_build_worker_begin_try, bm25a_build_worker_end_try,
    bm25a_build_worker_signal_scanned,
};
use crate::r3_bm25_ffi::pg_a::unique::UniqueBuilder;
use crate::r3_bm25_ffi::pg_a::with_mcxt;

const KNOB_TESTING_ENABLED: c_int = 8;

pub(crate) fn export_keys(bs: &mut BuildCtx) -> Result<(), SiftError> {
    for p in 0..bs.unique_partitions {
        if !bs.unique_keys[p].is_null() {
            let sp = bs.unique_keys[p];
            bs.unique_keys[p] = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_build_unique_spool_export_try(bs.shared, bs.worker, p as c_int, sp, eb)
            })?;
        }
    }
    Ok(())
}

unsafe extern "C" fn unique_part_add_cb(
    ctx: *mut c_void,
    key: u64,
    blk: u32,
    off: u16,
) -> SiftStatus {
    let ub = unsafe { &mut *(ctx.cast::<UniqueBuilder>()) };
    match ub.add(blk, off, key) {
        Ok(()) => SiftStatus::Ok,
        Err(e) => e.status(),
    }
}

pub(crate) fn build_unique_partition(
    shared: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    partition: c_int,
) -> Result<(), SiftError> {
    let mut sinfo = Bm25aSharedInfo::default();
    unsafe { bm25a_build_shared_info(shared, ptr::null(), &mut sinfo) };
    let cxt = crate::r3_bm25_ffi::pg_a::create_sub_mcxt(c"sift unique build partition", true)?;
    let res = with_mcxt(cxt, || {
        let mut ub = UniqueBuilder::begin(heap, index, cxt, sinfo.budget)?;
        let nsources = sinfo.nparticipants;
        for src in 0..nsources {
            host_try(|eb| unsafe {
                bm25a_build_unique_part_read_try(
                    shared,
                    src,
                    partition,
                    unique_part_add_cb,
                    (&raw mut ub).cast::<c_void>(),
                    eb,
                )
            })?;
            unsafe { bm25a_mem_sample() };
        }
        ub.finish()
    });
    let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(cxt, eb) });
    unsafe { bm25a_mem_sample() };
    res
}

fn shrink_by_group(bs: &mut BuildCtx, target: usize) -> Result<(), SiftError> {
    let (mut df, mut blob, mut dict, mut _f) = (0u64, 0u64, 0u64, 0);
    unsafe { bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut _f) };
    let lim = RunLimits {
        docs: build_group_docs(bs),
        df,
        blob,
        dict,
    };
    let metrics: Vec<RunMetric> = bs.runs.iter().map(|&r| run_metric_of(r)).collect();
    let ends = compute_group_ends(&metrics, lim);
    let ngroups = ends.len().max(1);
    let share = (target / ngroups).max(1);
    let mut kept = 0usize;
    let mut first = 0usize;
    for end in ends {
        let mut n = 0;
        host_try(|eb| unsafe {
            bm25a_build_shrink_runs_try(
                bs.runs[first..].as_mut_ptr(),
                (end - first) as c_int,
                share as c_int,
                bs.budget,
                bs.home,
                &mut n,
                eb,
            )
        })?;
        let nu = n.max(0) as usize;
        for i in 0..nu {
            bs.runs[kept + i] = bs.runs[first + i];
        }
        kept += nu;
        first = end;
    }
    bs.runs.truncate(kept);
    Ok(())
}

fn hand_over_runs(bs: &mut BuildCtx, part: *mut c_void) -> Result<(), SiftError> {
    with_mcxt(bs.cxt, || {
        let (empty, _) = inv_empty_and_spill(bs.inv);
        if !empty {
            spill(bs)?;
        }
        host_try(|eb| unsafe { bm25a_build_inv_park_unpark_free_try(bs.inv, 2, eb) })?;
        bs.inv = ptr::null_mut();
        let mut has_files = false;
        for &r in &bs.runs {
            let mut m = Bm25aRunMeta::default();
            unsafe { bm25a_build_run_meta(r, &mut m) };
            if m.is_spilled {
                has_files = true;
            }
        }
        if has_files {
            let (mut _d, mut _b, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);
            unsafe {
                bm25a_build_merge_limits(
                    bs.shared_budget,
                    bs.f21,
                    &mut _d,
                    &mut _b,
                    &mut _di,
                    &mut fanin,
                );
            }
            let target = ((fanin.max(1) as usize) / bs.nparticipants.max(1)).max(1);
            shrink_by_group(bs, target)?;
        }
        host_try(|eb| unsafe {
            bm25a_build_par_hand_over_try(
                bs.shared,
                part,
                bs.worker,
                bs.runs.as_mut_ptr(),
                bs.runs.len() as c_int,
                eb,
            )
        })
    })
}

pub(crate) fn build_worker_impl(seg: *mut c_void, toc: *mut c_void) -> Result<(), SiftError> {
    let (mut w, mut shared, mut part, mut heap, mut index, mut info) = (
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let mut worker_num = 0;
    host_try(|eb| unsafe {
        bm25a_build_worker_begin_try(
            seg,
            toc,
            &mut w,
            &mut shared,
            &mut part,
            &mut heap,
            &mut index,
            &mut info,
            &mut worker_num,
            eb,
        )
    })?;
    let mut sinfo = Bm25aSharedInfo::default();
    let mut idx_info = Bm25aIndexInfo::default();
    unsafe {
        bm25a_build_shared_info(shared, ptr::null(), &mut sinfo);
        bm25a_index_info(index, &mut idx_info);
    }
    let root = crate::r3_bm25_ffi::pg_a::create_sub_mcxt(c"sift build participant", true)?;
    let work_res = with_mcxt(root, || {
        let mut bs = build_begin(
            index,
            &idx_info,
            sinfo.budget,
            sinfo.budget,
            sinfo.scan_budget,
            sinfo.f21,
            true,
        )?;
        bs.shared = shared;
        bs.shared_budget = sinfo.budget;
        bs.nparticipants = sinfo.nparticipants.max(1) as usize;
        bs.worker = worker_num;
        bs.unique_partitions = sinfo.unique_partitions.max(0) as usize;
        host_try(|eb| unsafe {
            bm25a_build_home_init_try(
                bs.cxt,
                shared,
                worker_num,
                sinfo.resident_budget,
                &mut bs.home,
                eb,
            )
        })?;
        let mut tracker = ptr::null_mut();
        if unsafe { bm25a_testing_knob(KNOB_TESTING_ENABLED) } != 0 {
            let mut _t = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_build_mem_tracker_try(3, shared, ptr::null(), 0, worker_num, &mut _t, eb)
            })?;
        }
        host_try(|eb| unsafe {
            bm25a_build_mem_tracker_try(
                0,
                bs.cxt,
                c"bm25_build_worker".as_ptr(),
                sinfo.scan_budget,
                0,
                &mut tracker,
                eb,
            )
        })?;
        let reltuples = build_scan(&mut bs, heap, info, true, false)?;
        let mut _dummy = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_build_mem_tracker_try(1, tracker, ptr::null(), 0, 0, &mut _dummy, eb)
        })?;
        hand_over_runs(&mut bs, part)?;
        export_keys(&mut bs)?;
        unsafe { bm25a_build_par_add_counts(shared, reltuples, bs.indexed) };
        unsafe { bm25a_mem_sample() };
        let bcxt = bs.cxt;
        drop(bs);
        host_try(|eb| unsafe { bm25a_mcxt_delete_try(bcxt, eb) })?;
        if unsafe { bm25a_testing_knob(KNOB_TESTING_ENABLED) } != 0 {
            let mut _t = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_build_mem_tracker_try(0, root, ptr::null(), 0, 0, &mut _t, eb)
            })?;
            unsafe { bm25a_mem_sample() };
        }
        unsafe { bm25a_build_worker_signal_scanned(shared) };
        ranges_worker_impl(shared, heap, index, seg)?;
        unsafe { bm25a_mem_sample() };
        Ok(())
    });
    let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(root, eb) });
    let end_res = host_try(|eb| unsafe { bm25a_build_worker_end_try(w, eb) });
    work_res?;
    end_res
}
