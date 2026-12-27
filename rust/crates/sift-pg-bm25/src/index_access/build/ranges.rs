//! Parallel posting range encoding, worker loop, FST streaming, stitching, and
//! parallel unique partition checking.

use crate::index_access::ranges_exec::{
    build_run_meta_rs, ranges_prepare_write_rs, ranges_stitch_finish_rs, ranges_stitch_one_rs,
    ranges_stitch_plan_fits_rs, ranges_stream_worker_rs, ranges_write_fst_rs, ranges_write_one_rs,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::build_plan::{admit_range_writers, runs_score_ref_avgdl, stitch_leader_budget};
use sift_host::SiftError;
use sift_pg_base::host_result;

use crate::SiftSegEntry;
use crate::index_access::build::runs::progress_segment_cb;
use crate::index_access::build::{BuildCtx, build_unique_partition};
use crate::index_access::host::build::Bm25aRangesInfo;
use crate::index_access::host::build::Bm25aRunMeta;
use crate::index_access::host::build::Bm25aSharedInfo;
use crate::index_access::host::build::bm25a_build_shared_info;
use crate::index_access::host::build::bm25a_ranges_exec_write_try;
use crate::index_access::host::build::bm25a_ranges_info;
use crate::index_access::host::build::bm25a_ranges_publish_leaf;
use crate::index_access::host::build::bm25a_ranges_segw_ext_fst;
use crate::index_access::host::build::bm25a_ranges_spin_op;
use crate::index_access::host::build::bm25a_ranges_wait_try;
use crate::index_access::host::system::bm25a_phase_visit;
use crate::index_access::host::system::bm25a_testing_knob;

use crate::consts::{MAX_MERGE_FANIN, WAIT_RANGE_FIN};
use crate::seg_abi::SIFT_SEGFMT_FIELDLIVE;
use sift_pg_base::abi::consts::SIFT_MEM_MIN_MAINT_BYTES;

const WAIT_NEWS: c_int = 0;
const WAIT_UNIQUE_READY: c_int = 1;
const WAIT_UNIQUE_FINISHED: c_int = 2;

const SPIN_TAKE_RANGE: c_int = 0;
const SPIN_CLAIM_FST: c_int = 1;
const SPIN_TAKE_UNIQUE_PART: c_int = 2;
const SPIN_INC_UNIQUE_DONE: c_int = 3;
const SPIN_CLOSE: c_int = 4;
const SPIN_RANGE_FIN_POLL: c_int = 5;
const SPIN_RANGE_TAKEN_POLL: c_int = 6;
const SPIN_SET_UNIQUE_SOURCES: c_int = 7;

const KNOB_SEGFMT: c_int = 3;
const KNOB_FAIL_MERGE: c_int = 4;
const KNOB_FAIL_WHO: c_int = 5;
const VISIT_RANGES_WRITE: c_int = 3;

fn check_unique_loop(
    shared: *mut c_void,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    let mut sinfo = Bm25aSharedInfo::default();
    unsafe { bm25a_build_shared_info(shared, ptr::null(), &mut sinfo) };
    loop {
        let part = unsafe { bm25a_ranges_spin_op(shared, SPIN_TAKE_UNIQUE_PART, 0) };
        if part >= sinfo.unique_partitions {
            return Ok(());
        }
        build_unique_partition(shared, heap, index, part)?;
        unsafe { bm25a_ranges_spin_op(shared, SPIN_INC_UNIQUE_DONE, 0) };
    }
}

pub(crate) fn ranges_check_unique(
    shared: *mut c_void,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    sources: c_int,
) -> Result<(), SiftError> {
    unsafe { bm25a_ranges_spin_op(shared, SPIN_SET_UNIQUE_SOURCES, sources) };
    check_unique_loop(shared, heap, index)?;
    unsafe { host_result!(bm25a_ranges_wait_try(shared, WAIT_UNIQUE_FINISHED, 0)) }
}

pub(crate) fn ranges_worker_impl(
    shared: *mut c_void,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    seg: *mut c_void,
) -> Result<(), SiftError> {
    let mut sinfo = Bm25aSharedInfo::default();
    unsafe { bm25a_build_shared_info(shared, ptr::null(), &mut sinfo) };
    if sinfo.unique_partitions > 0 {
        unsafe { host_result!(bm25a_ranges_wait_try(shared, WAIT_UNIQUE_READY, 0)) }?;
        check_unique_loop(shared, heap, index)?;
    }
    let mut seen = 0i32;
    loop {
        unsafe { host_result!(bm25a_ranges_wait_try(shared, WAIT_NEWS, seen)) }?;
        let mut rinfo = Bm25aRangesInfo::default();
        unsafe { bm25a_ranges_info(shared, &mut rinfo) };
        if rinfo.seg_gen == seen {
            return Ok(());
        }
        let writer = rinfo.worker_num < rinfo.writers;
        if writer && rinfo.stream {
            unsafe { ranges_stream_worker_rs(shared, index, seg) }?;
        } else if writer {
            loop {
                let i = unsafe { bm25a_ranges_spin_op(shared, SPIN_TAKE_RANGE, rinfo.seg_gen) };
                if i < 0 {
                    break;
                }
                unsafe { ranges_write_one_rs(shared, index, rinfo.seg_gen, i, sinfo.budget) }?;
            }
            if unsafe { bm25a_ranges_spin_op(shared, SPIN_CLAIM_FST, rinfo.seg_gen) } != 0 {
                unsafe { ranges_write_fst_rs(shared, rinfo.seg_gen) }?;
            }
        }
        seen = rinfo.seg_gen;
    }
}

pub(crate) fn ranges_close_impl(shared: *mut c_void) {
    unsafe { bm25a_ranges_spin_op(shared, SPIN_CLOSE, 0) };
}

pub(crate) fn ranges_publish_impl(shared: *mut c_void, ncuts: c_int, writers: c_int, stream: bool) {
    unsafe { bm25a_ranges_publish_leaf(shared, ncuts, writers, stream) };
}

pub(crate) fn ranges_stitch_impl(
    shared: *mut c_void,
    index: *mut sift_abi::HostRel,
    sw: *mut c_void,
    entry: *mut SiftSegEntry,
) -> Result<(), SiftError> {
    let mut sinfo = Bm25aSharedInfo::default();
    let mut rinfo = Bm25aRangesInfo::default();
    unsafe {
        bm25a_build_shared_info(shared, ptr::null(), &mut sinfo);
        bm25a_ranges_info(shared, &mut rinfo);
    }
    let is_seg_merge = rinfo.nsegs > 0;
    let plan_fits = if is_seg_merge {
        unsafe { ranges_stitch_plan_fits_rs(shared) }
    } else {
        true
    };
    let force_full =
        bm25a_testing_knob(KNOB_FAIL_MERGE) > 0 && bm25a_testing_knob(KNOB_FAIL_WHO) == 1;
    let budget = stitch_leader_budget(
        sinfo.budget,
        is_seg_merge,
        SIFT_MEM_MIN_MAINT_BYTES,
        plan_fits,
        force_full,
    );
    if rinfo.external_fst {
        unsafe { bm25a_ranges_segw_ext_fst(sw) };
    }
    let mut next = 0i32;
    while next < rinfo.nranges {
        if unsafe { bm25a_ranges_spin_op(shared, SPIN_RANGE_FIN_POLL, next) } != 0 {
            unsafe { ranges_stitch_one_rs(shared, sw, rinfo.seg_gen, next) }?;
            next += 1;
        } else if budget > 0
            && budget >= rinfo.writer_mem
            && unsafe { bm25a_ranges_spin_op(shared, SPIN_RANGE_TAKEN_POLL, next) } == 0
        {
            let i = unsafe { bm25a_ranges_spin_op(shared, SPIN_TAKE_RANGE, rinfo.seg_gen) };
            if i >= 0 {
                unsafe { ranges_write_one_rs(shared, index, rinfo.seg_gen, i, budget) }?;
            } else {
                unsafe { host_result!(bm25a_ranges_wait_try(shared, WAIT_RANGE_FIN, next)) }?;
            }
        } else {
            unsafe { host_result!(bm25a_ranges_wait_try(shared, WAIT_RANGE_FIN, next)) }?;
        }
    }
    unsafe { ranges_stitch_finish_rs(shared, sw, rinfo.seg_gen, rinfo.external_fst, entry) }
}

pub(crate) fn ranges_write(
    bs: &mut BuildCtx,
    first: usize,
    nruns: usize,
    spool: bool,
    seg_gen: u64,
    entry: &mut SiftSegEntry,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        bm25a_phase_visit(VISIT_RANGES_WRITE);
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
            build_run_meta_rs(bs.runs[first + i], &mut m);
            ndocs[i] = m.ndocs;
            sum_dl[i] = m.sum_dl;
            nfields[i] = m.nfields;
            blobs[i] = m.maxblob;
            sum_fdl[i] = m.sum_fdl;
        }
        let segfmt = bm25a_testing_knob(KNOB_SEGFMT);
        let skip_fields = segfmt > 0 && segfmt < i64::from(SIFT_SEGFMT_FIELDLIVE);
        let (avgdl, avgdl_ref) = runs_score_ref_avgdl(
            &ndocs[..nruns],
            &sum_dl[..nruns],
            &sum_fdl[..nruns],
            &nfields[..nruns],
            skip_fields,
        );
        let mut sref = bs.sref;
        sref.avgdl = avgdl;
        if !skip_fields {
            sref.avgdl_ref = avgdl_ref;
        }

        let mut ncuts = 0;
        let mut reader_mem = 0usize;
        let mut splittable = false;
        let mut plan_opaque = ptr::null_mut();
        // First probe splittability + reader_mem with writers = 0

        ranges_prepare_write_rs(
            bs.shared,
            bs.runs[first..].as_mut_ptr(),
            nruns as c_int,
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
        let (writer_mem, writers) = admit_range_writers(
            bs.nworkers_launched,
            bs.shared_budget,
            reader_mem,
            &blobs[..nruns],
        );
        if writers <= 0 {
            return Ok(false);
        }
        // Second call computes cuts and populates shared ranges

        ranges_prepare_write_rs(
            bs.shared,
            bs.runs[first..].as_mut_ptr(),
            nruns as c_int,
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

        host_result!(bm25a_ranges_exec_write_try(
            bs.shared,
            bs.pcxt,
            bs.index,
            bs.wt,
            bs.runs[first..].as_mut_ptr(),
            nruns as c_int,
            spool,
            bs.attr_layout != 0,
            ncuts,
            writers,
            seg_gen,
            &bs.sref,
            plan_opaque,
            progress_segment_cb,
            core::ptr::from_mut(bs).cast::<c_void>(),
            entry
        ))?;
        Ok(true)
    }
}
