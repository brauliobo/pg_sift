use crate::SiftSegEntry;
use crate::consts::MAX_MERGE_FANIN;
#[cfg(feature = "testing")]
use crate::index_access::build::io::{UniqueGate, hold_at_unique_gate};
use crate::index_access::build::runs::progress_segment_cb;
use crate::index_access::build::{BuildCtx, build_unique_partition};
use crate::index_access::host::build::Bm25aRunMeta;
use crate::index_access::ranges_exec::{
    build_run_meta_rs, ranges_prepare_write_rs, ranges_stitch_finish_rs, ranges_stitch_one_rs,
    ranges_stitch_plan_fits_rs, ranges_stream_worker_rs, ranges_write_fst_rs, ranges_write_one_rs,
};
use crate::index_access::safe_requests::{count_visit, test_setting};
use crate::index_access::shared_build::{BuildShare, Wait};
use crate::seg_abi::{SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE};
use crate::writer::CSiftSegmentWriter;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::DsmSegment;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::build_plan::{admit_range_writers, runs_score_ref_avgdl, stitch_leader_budget};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_MEM_MIN_MAINT_BYTES;
const KNOB_SEGFMT: c_int = 3;
const KNOB_FAIL_MERGE: c_int = 4;
const KNOB_FAIL_WHO: c_int = 5;
const VISIT_RANGES_WRITE: c_int = 3;
fn check_unique_loop(shared: &BuildShare, heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    let partitions = shared.info()?.unique_partitions;
    loop {
        #[cfg(feature = "testing")]
        hold_at_unique_gate(UniqueGate::Take)?;
        let part = shared.take_unique_part()?;
        if part >= partitions {
            return Ok(());
        }
        build_unique_partition(shared, heap, index, part)?;
        shared.finish_unique_part()?;
    }
}
pub(crate) fn ranges_check_unique(
    shared: &BuildShare,
    heap: &HostRel,
    index: &HostRel,
    sources: c_int,
) -> Result<(), SiftError> {
    shared.set_unique_sources(sources)?;
    check_unique_loop(shared, heap, index)?;
    shared.wait(Wait::UniqueKeysChecked)
}
/// Does the part of a worker in a build of `index`, or in a merge, which has no `heap`.
pub(crate) fn ranges_worker_impl(
    shared: &BuildShare,
    heap: Option<&HostRel>,
    index: &HostRel,
    seg: &DsmSegment,
) -> Result<(), SiftError> {
    let sinfo = shared.info()?;
    if let Some(heap) = heap
        && sinfo.unique_partitions > 0
    {
        shared.wait(Wait::UniqueKeysWritten)?;
        check_unique_loop(shared, heap, index)?;
    }
    let mut seen = 0;
    loop {
        shared.wait(Wait::NextGroup(seen))?;
        let rinfo = shared.ranges()?;
        if rinfo.seg_gen == seen {
            return Ok(());
        }
        let writer = rinfo.worker_num < rinfo.writers;
        if writer && rinfo.stream {
            ranges_stream_worker_rs(shared, index, seg)?;
        } else if writer {
            while let Some(range) = shared.take_range(rinfo.seg_gen)? {
                ranges_write_one_rs(shared, index, rinfo.seg_gen, range, sinfo.budget)?;
            }
            if shared.claim_dictionary(rinfo.seg_gen)? {
                ranges_write_fst_rs(shared, rinfo.seg_gen)?;
            }
        }
        seen = rinfo.seg_gen;
    }
}
pub(crate) fn ranges_stitch_impl(
    shared: &BuildShare,
    index: &HostRel,
    writer: &mut CSiftSegmentWriter,
    entry: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    let (sinfo, rinfo) = (shared.info()?, shared.ranges()?);
    let is_seg_merge = rinfo.nsegs > 0;
    let plan_fits = if is_seg_merge { ranges_stitch_plan_fits_rs(shared)? } else { true };
    let force_full = test_setting(KNOB_FAIL_MERGE) > 0 && test_setting(KNOB_FAIL_WHO) == 1;
    let budget = stitch_leader_budget(sinfo.budget, is_seg_merge, SIFT_MEM_MIN_MAINT_BYTES, plan_fits, force_full);
    writer.external_fst |= rinfo.external_fst && writer.fmt >= SIFT_SEGFMT_F21;
    for next in 0..rinfo.nranges {
        while !shared.range_is_written(next)? {
            if budget > 0
                && budget >= rinfo.writer_mem
                && !shared.range_is_taken(next)?
                && let Some(range) = shared.take_range(rinfo.seg_gen)?
            {
                ranges_write_one_rs(shared, index, rinfo.seg_gen, range, budget)?;
                continue;
            }
            shared.wait(Wait::Range(next))?;
        }
        ranges_stitch_one_rs(shared, writer, rinfo.seg_gen, next)?;
    }
    ranges_stitch_finish_rs(shared, writer, rinfo.seg_gen, rinfo.external_fst, entry)
}
pub(crate) fn ranges_write(
    bs: &mut BuildCtx<'_>,
    shared: &BuildShare,
    first: usize,
    nruns: usize,
    spool: bool,
    seg_gen: u64,
    entry: &mut SiftSegEntry,
) -> Result<bool, SiftError> {
    unsafe {
        count_visit(VISIT_RANGES_WRITE);
        if nruns > MAX_MERGE_FANIN || nruns == 0 {
            return Ok(false);
        }
        let mut ndocs = [0u64; MAX_MERGE_FANIN];
        let mut sum_dl = [0u64; MAX_MERGE_FANIN];
        let mut sum_fdl = [[0u64; SIFT_MAX_FIELDS]; MAX_MERGE_FANIN];
        let mut nfields: [c_int; MAX_MERGE_FANIN] = [0; MAX_MERGE_FANIN];
        let mut blobs = [0u64; MAX_MERGE_FANIN];
        for i in 0..nruns {
            let mut m = Bm25aRunMeta::default();
            build_run_meta_rs((bs.runs[first + i]).cast_const().cast(), &mut m);
            ndocs[i] = m.ndocs;
            sum_dl[i] = m.sum_dl;
            nfields[i] = m.nfields;
            blobs[i] = m.maxblob;
            sum_fdl[i] = m.sum_fdl;
        }
        let segfmt = test_setting(KNOB_SEGFMT);
        let skip_fields = segfmt > 0 && segfmt < i64::from(SIFT_SEGFMT_FIELDLIVE);
        let (avgdl, avgdl_ref) =
            runs_score_ref_avgdl(&ndocs[..nruns], &sum_dl[..nruns], &sum_fdl[..nruns], &nfields[..nruns], skip_fields);
        let mut sref = bs.sref;
        sref.avgdl = avgdl;
        if !skip_fields {
            sref.avgdl_ref = avgdl_ref;
        }
        let (mut ncuts, mut reader_mem, mut splittable) = (0, 0usize, false);
        let mut plan_opaque = ptr::null_mut();
        ranges_prepare_write_rs(
            shared,
            bs.runs[first..].as_mut_ptr(),
            nruns as i32,
            spool,
            0,
            0,
            &sref,
            &mut ncuts,
            &mut reader_mem,
            &mut splittable,
            &mut plan_opaque,
        )?;
        if !splittable {
            return Ok(false);
        }
        let (writer_mem, writers) =
            admit_range_writers(bs.nworkers_launched, bs.shared_budget, reader_mem, &blobs[..nruns]);
        if writers <= 0 {
            return Ok(false);
        }
        ranges_prepare_write_rs(
            shared,
            bs.runs[first..].as_mut_ptr(),
            nruns as i32,
            spool,
            writers,
            writer_mem,
            &sref,
            &mut ncuts,
            &mut reader_mem,
            &mut splittable,
            &mut plan_opaque,
        )?;
        if ncuts <= 0 {
            return Ok(false);
        }
        sift_pg_base::guard::call_host(|__err| {
            crate::index_access::ranges_exec::ranges_exec_write_rs(
                shared,
                bs.pcxt,
                &*bs.index,
                bs.wt,
                bs.runs[first..].as_mut_ptr(),
                nruns as i32,
                spool,
                bs.attr_layout != 0,
                ncuts,
                writers,
                seg_gen,
                &bs.sref,
                progress_segment_cb,
                core::ptr::from_mut(bs).cast::<c_void>(),
                entry,
                __err,
            )
        })?;
        Ok(true)
    }
}
