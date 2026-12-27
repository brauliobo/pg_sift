//! Parallel BM25 build worker, run hand-over/shrinking, and unique partition
//! checking.

use crate::index_access::build::progress::build_home_init_rs;
use crate::index_access::build::progress::build_mem_tracker_rs;
use crate::index_access::build::progress::build_worker_signal_scanned_rs;
use crate::index_access::ranges_exec::{
    build_par_hand_over_rs, build_run_meta_rs, build_unique_part_read_rs,
    build_unique_spool_export_rs,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_bm25::merge_policy::{RunLimits, RunMetric};
use sift_host::SiftError;
use sift_pg_base::host_result;

use crate::index_access::build::ranges::ranges_worker_impl;
use crate::index_access::build::runs::build_group_docs;
use crate::index_access::build::runs::compute_group_ends;
use crate::index_access::build::runs::run_metric_of;
use crate::index_access::build::runs::spill;
use crate::index_access::build::{BuildCtx, build_begin, build_scan};
use crate::index_access::host::build::Bm25aRunMeta;
use crate::index_access::host::build::Bm25aSharedInfo;
use crate::index_access::host::build::bm25a_build_merge_limits;
use crate::index_access::host::build::bm25a_build_par_add_counts;
use crate::index_access::host::build::bm25a_build_shared_info;
use crate::index_access::host::build::bm25a_build_shrink_runs_try;
use crate::index_access::host::build::bm25a_build_worker_begin_try;
use crate::index_access::host::build::bm25a_build_worker_end_try;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::index_access::host::system::bm25a_index_info;
use crate::index_access::host::system::bm25a_mcxt_delete;
use crate::index_access::host::system::bm25a_mem_sample;
use crate::index_access::host::system::bm25a_testing_knob;
use crate::index_access::unique::UniqueBuilder;
use crate::index_access::with_mcxt;

use crate::consts::KNOB_TESTING_ENABLED;

pub(crate) fn export_keys(bs: &mut BuildCtx) -> Result<(), SiftError> {
    for p in 0..bs.unique_partitions {
        if !bs.unique_keys[p].is_null() {
            let sp = bs.unique_keys[p];
            bs.unique_keys[p] = ptr::null_mut();
            unsafe { build_unique_spool_export_rs(bs.shared, bs.worker, p as c_int, sp) }?;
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
    heap: *mut HostRel,
    index: *mut HostRel,
    partition: c_int,
) -> Result<(), SiftError> {
    let mut sinfo = Bm25aSharedInfo::default();
    unsafe { bm25a_build_shared_info(shared, ptr::null(), &mut sinfo) };
    let cxt = crate::index_access::create_sub_mcxt(c"sift unique build partition", true)?;
    let res = with_mcxt(cxt, || {
        let mut ub = UniqueBuilder::begin(heap, index, cxt, sinfo.budget)?;
        let nsources = sinfo.nparticipants;
        for src in 0..nsources {
            unsafe {
                host_result!(build_unique_part_read_rs(
                    shared,
                    src,
                    partition,
                    unique_part_add_cb,
                    (&raw mut ub).cast::<c_void>()
                ))
            }?;
            bm25a_mem_sample();
        }
        ub.finish()
    });
    unsafe { bm25a_mcxt_delete(cxt) };
    bm25a_mem_sample();
    res
}

fn shrink_by_group(bs: &mut BuildCtx, target: usize) -> Result<(), SiftError> {
    let (mut df, mut blob, mut dict, mut _f) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut _f);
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
        let n = unsafe {
            bm25a_build_shrink_runs_try(
                bs.runs[first..].as_mut_ptr(),
                (end - first) as c_int,
                share as c_int,
                bs.budget,
                bs.home,
            )
        }?;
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
        let empty = bs.inv_empty();
        if !empty {
            spill(bs)?;
        }
        bs.free_inv()?;
        let mut has_files = false;
        for &r in &bs.runs {
            let mut m = Bm25aRunMeta::default();
            unsafe { build_run_meta_rs(r, &mut m) };
            if m.is_spilled {
                has_files = true;
            }
        }
        if has_files {
            let (mut _d, mut _b, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);

            bm25a_build_merge_limits(
                bs.shared_budget,
                bs.f21,
                &mut _d,
                &mut _b,
                &mut _di,
                &mut fanin,
            );

            let target = ((fanin.max(1) as usize) / bs.nparticipants.max(1)).max(1);
            shrink_by_group(bs, target)?;
        }
        unsafe {
            build_par_hand_over_rs(
                bs.shared,
                part,
                bs.worker,
                bs.runs.as_mut_ptr(),
                bs.runs.len() as c_int,
            )
        }
    })
}

pub(crate) fn build_worker_impl(seg: *mut c_void, toc: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (mut w, mut shared, mut part, mut heap, mut index, mut info) = (
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let mut worker_num = 0;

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
        )?;
        let mut sinfo = Bm25aSharedInfo::default();
        let mut idx_info = Bm25aIndexInfo::default();

        bm25a_build_shared_info(shared, ptr::null(), &mut sinfo);
        bm25a_index_info(index, &mut idx_info);

        let root = crate::index_access::create_sub_mcxt(c"sift build participant", true)?;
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

            host_result!(build_home_init_rs(
                bs.cxt,
                shared,
                worker_num,
                sinfo.resident_budget,
                &mut bs.home
            ))?;
            let mut tracker = ptr::null_mut();
            if bm25a_testing_knob(KNOB_TESTING_ENABLED) != 0 {
                let mut _t = ptr::null_mut();
                build_mem_tracker_rs(3, shared, ptr::null(), 0, worker_num, &mut _t)?;
            }

            build_mem_tracker_rs(
                0,
                bs.cxt.cast(),
                c"bm25_build_worker".as_ptr(),
                sinfo.scan_budget,
                0,
                &mut tracker,
            )?;
            let reltuples = build_scan(&mut bs, heap, info, true, false)?;
            let mut _dummy = ptr::null_mut();
            build_mem_tracker_rs(1, tracker.cast(), ptr::null(), 0, 0, &mut _dummy)?;
            hand_over_runs(&mut bs, part)?;
            export_keys(&mut bs)?;
            bm25a_build_par_add_counts(shared, reltuples, bs.indexed);
            bm25a_mem_sample();
            let bcxt = bs.cxt;
            drop(bs);
            bm25a_mcxt_delete(bcxt);
            if bm25a_testing_knob(KNOB_TESTING_ENABLED) != 0 {
                let mut _t = ptr::null_mut();
                build_mem_tracker_rs(0, root.cast(), ptr::null(), 0, 0, &mut _t)?;
                bm25a_mem_sample();
            }
            build_worker_signal_scanned_rs(shared);
            ranges_worker_impl(shared, heap, index, seg)?;
            bm25a_mem_sample();
            Ok(())
        });
        bm25a_mcxt_delete(root);
        let end_res = bm25a_build_worker_end_try(w);
        work_res?;
        end_res
    }
}
