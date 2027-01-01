use crate::consts::KNOB_TESTING_ENABLED;
use crate::index_access::build::progress::build_worker_signal_scanned_rs;
use crate::index_access::build::ranges::ranges_worker_impl;
use crate::index_access::build::runs::{build_group_docs, compute_group_ends, run_metric_of, spill};
use crate::index_access::build::{BuildCtx, build_begin, build_scan};
use crate::index_access::host::build::bm25a_build_merge_limits;
use crate::index_access::host::system::{bm25a_mcxt_delete, bm25a_mem_sample};
use crate::index_access::in_context;
use crate::index_access::ranges_exec::{build_par_hand_over_rs, build_unique_spool_export_rs, read_unique_part};
use crate::index_access::safe_requests::{index_info, test_setting};
use crate::index_access::shared_build::BuildShare;
use crate::index_access::unique::UniqueBuilder;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_bm25::merge_policy::{RunLimits, RunMetric};
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
pub(crate) fn export_keys(bs: &mut BuildCtx<'_>) -> Result<(), SiftError> {
    let Some(shared) = bs.shared else {
        return Ok(());
    };
    for p in 0..bs.unique_partitions {
        if let Some(spool) = bs.unique_keys[p].take() {
            build_unique_spool_export_rs(shared, bs.worker, p as c_int, spool)?;
        }
    }
    Ok(())
}
pub(crate) fn build_unique_partition(
    shared: &BuildShare,
    heap: &HostRel,
    index: &HostRel,
    partition: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let sinfo = shared.info()?;
        let res = in_context(c"sift unique build partition", true, |cx| {
            let mut keys = UniqueBuilder::begin(heap, index, cx, sinfo.budget)?;
            for source in 0..sinfo.nparticipants {
                read_unique_part(shared, source, partition, |key, blk, off| keys.add(blk, off, key))?;
                bm25a_mem_sample();
            }
            keys.finish()
        });
        bm25a_mem_sample();
        res
    }
}
fn shrink_by_group(bs: &mut BuildCtx<'_>, target: usize) -> Result<(), SiftError> {
    let (mut df, mut blob, mut dict, mut _f) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut _f);
    let lim = RunLimits { docs: build_group_docs(bs), df, blob, dict };
    let metrics: Vec<RunMetric> = bs.runs.iter().map(|r| run_metric_of(r)).collect();
    let ends = compute_group_ends(&metrics, lim);
    let ngroups = ends.len().max(1);
    let share = (target / ngroups).max(1);
    let mut inputs = core::mem::take(&mut bs.runs).into_iter();
    let mut first = 0;
    for end in ends {
        let runs = inputs.by_ref().take(end - first).collect();
        bs.runs.extend(crate::index_access::build::runs::shrink_group(runs, share, bs.budget, bs.home)?);
        first = end;
    }
    Ok(())
}
fn hand_over_runs(
    bs: &mut BuildCtx<'_>,
    shared: &BuildShare,
    part: &mut crate::index_access::build::io::CBuildPart,
) -> Result<(), SiftError> {
    bs.cxt.switch(|| {
        let empty = bs.inv_empty();
        if !empty {
            spill(bs)?;
        }
        bs.free_inv()?;
        let has_files = bs.runs.iter().any(|r| r.storage.mem < r.storage.len);
        if has_files {
            let (mut _d, mut _b, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);
            bm25a_build_merge_limits(bs.shared_budget, bs.f21, &mut _d, &mut _b, &mut _di, &mut fanin);
            let target = ((fanin.max(1) as usize) / bs.nparticipants.max(1)).max(1);
            shrink_by_group(bs, target)?;
        }
        unsafe { build_par_hand_over_rs(shared, part, bs.worker, &bs.runs) }
    })
}
pub(crate) fn build_worker_impl(
    seg: &sift_abi::handles::DsmSegment,
    shared: &BuildShare,
    part: &mut crate::index_access::build::io::CBuildPart,
    heap: &HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
    worker_num: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let sinfo = shared.info()?;
        let idx_info = index_info(index)?;
        in_context(c"sift build participant", true, |_root| {
            let storage = crate::index_access::build::RunStorage {
                shared,
                worker: worker_num,
                resident_budget: sinfo.resident_budget,
            };
            let mut bs = build_begin(
                index,
                &idx_info,
                sinfo.budget,
                sinfo.budget,
                sinfo.scan_budget,
                sinfo.f21,
                true,
                Some(storage),
            )?;
            bs.shared_budget = sinfo.budget;
            bs.nparticipants = sinfo.nparticipants.max(1) as usize;
            bs.unique_partitions = sinfo.unique_partitions.max(0) as usize;
            #[cfg(feature = "testing")]
            if test_setting(KNOB_TESTING_ENABLED) != 0 {
                crate::planner_maintenance::exports_plan::mem_track(shared, worker_num);
            }
            let tracker = crate::planner_maintenance::Budget::build(c"bm25_build_worker", bs.cxt, sinfo.scan_budget)?;
            let reltuples = build_scan(&mut bs, heap, info, true, false)?;
            tracker.check()?;
            hand_over_runs(&mut bs, shared, part)?;
            export_keys(&mut bs)?;
            shared.add_counts(reltuples, bs.indexed)?;
            bm25a_mem_sample();
            let bcxt = bs.cxt;
            drop(bs);
            bm25a_mcxt_delete(Some(bcxt));
            if test_setting(KNOB_TESTING_ENABLED) != 0 {
                #[cfg(feature = "testing")]
                crate::planner_maintenance::watch_memory(_root)?;
                bm25a_mem_sample();
            }
            build_worker_signal_scanned_rs(shared)?;
            ranges_worker_impl(shared, Some(heap), index, seg)?;
            bm25a_mem_sample();
            Ok(())
        })
    }
}
