//! `CREATE INDEX` and `REINDEX`: the build of an index from its heap.

use core::ptr;

use sift_abi::{HostRel, PgIndexInfo};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;

use super::sample::has_int_key;
use super::{Build, sample_plan, show_phase};
use crate::f2::consts::SIFT_F2_PHASE_WRITE;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::build::core::SIFT_TIER_COLD_L2;
use crate::f2::storage::build::core::par::build_parallel;
use crate::f2::storage::build::core::pg::build::{
    BuildInfo, sift_r3_bld_ambuild_after_ranges_try, sift_r3_bld_ambuild_epilogue_try, sift_r3_bld_ambuild_prelude_try,
    sift_r3_bld_ambuild_setup_try, sift_r3_bld_ambuildempty_try, sift_r3_bld_f2_progress_phase,
    sift_r3_bld_forget_file_try, sift_r3_bld_gate_scan_try, sift_r3_bld_info_flags, sift_r3_bld_set_col_building,
    sift_r3_bld_stats_on_error, sift_r3_bld_stats_set,
};
use crate::f2::storage::build::core::staging::{pool_memory, spills_at_once};
use crate::f2::storage::codec::p1::merge::WorkerSummary;
use crate::f2::storage::codec::p1::sift_r3_p1_build_shared_codecs;
use crate::f2::storage::common::scope_alloc;
use crate::host::sift_progress_build_unit;

/// C-ABI mirror of `IndexBuildResult` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CIndexBuildResult {
    pub heap_tuples: f64,
    pub index_tuples: f64,
}
const _: () = assert!(size_of::<CIndexBuildResult>() == 16);

impl Build {
    /// Merges the staged rows of a build without workers, and commits the parts.
    fn merge_alone(&mut self, flags: BuildInfo) -> Result<(), SiftError> {
        let Some(codecs) = self.with_stage(|stage, build| {
            stage.check_unique(build, None)?;
            let summary = stage.summary();
            // SAFETY: the relation is open, the summary lives until the codecs are set, and the stage gets the codecs.
            unsafe {
                sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
                let worker = summary.as_ref().map(WorkerSummary::Local);
                let codecs = sift_r3_p1_build_shared_codecs(&*build.f(), SIFT_TIER_COLD_L2, worker)?;
                stage.set_codecs(codecs);
                Ok(codecs)
            }
        })?
        else {
            return Ok(());
        };
        self.fuse_begin()?;
        // SAFETY: the stage keeps the codecs.
        unsafe { self.fuse_decide(codecs, 1)? };
        show_phase(c"spill_merge", self.ranges.len());
        self.with_stage(|stage, build| stage.merge(build, None))?;
        self.fuse_flush()?;
        show_phase(c"write", 1);
        self.commit_ranges()?;
        sift_progress_build_unit();
        self.fuse_finish(flags.is_concurrent)
    }

    /// Scans the heap and writes the parts, with workers if there are any.
    ///
    /// # Safety
    /// `info` must be that of the index.
    unsafe fn run(&mut self, info: *mut PgIndexInfo) -> Result<CIndexBuildResult, SiftError> {
        // SAFETY: the caller promises it, and the relations are open.
        unsafe {
            if let Some(counts) = build_parallel(self, info)? {
                return Ok(counts);
            }
            let flags = sift_r3_bld_info_flags(info);
            self.refresh_budget(1)?;
            let stats = self.stats.as_ptr().cast_mut().cast();
            if self.ranges.len() > 1 || flags.is_unique {
                let at_once = spills_at_once(self.est_bytes, pool_memory(self.budget));
                self.begin_stage((at_once, self.est_bytes as usize), None, stats)?;
            }
            sift_r3_bld_gate_scan_try()?;
            let heap_tuples = self.scan(info, ptr::null_mut(), true, ptr::null_mut())?;
            self.merge_alone(flags)?;
            sift_r3_bld_stats_set(stats.cast(), self.ranges.len() as i32, self.parts_written, 0);
            Ok(CIndexBuildResult { heap_tuples, index_tuples: 0.0 })
        }
    }
}

unsafe fn build_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> Result<*mut CIndexBuildResult, SiftError> {
    // SAFETY: PostgreSQL hands over open relations and the description of the index.
    unsafe {
        let result = scope_alloc(size_of::<CIndexBuildResult>(), true)?.cast::<CIndexBuildResult>();
        let cx = sift_r3_mcxt_current();
        let (mut outer, mut start, mut choices) = (0, 0, [0; 3]);
        sift_r3_bld_ambuild_prelude_try(heap, index, info, &mut outer, &mut start, &mut choices)?;
        let mut made = None;
        let done = (|| -> Result<(), SiftError> {
            let (first, mut plan, sample_cx) = sift_r3_bld_ambuild_setup_try(heap, index, info, &choices, cx)?;
            let build = made.insert(first);
            if plan.rows.is_null() && has_int_key(build) {
                plan = sample_plan(heap, build.budget, sift_r3_bld_info_flags(info).is_concurrent)?;
            }
            build.split(info, &plan)?;
            sift_r3_bld_ambuild_after_ranges_try(index, sample_cx, heap)?;
            *result = build.run(info)?;
            show_phase(c"publish", 0);
            Ok(())
        })();
        if done.is_err() {
            sift_r3_bld_stats_on_error();
        }
        let summary = made.map(|mut build| {
            build.abort_ranges();
            build.close(done.is_err());
            let summary = (build.count, build.tiny, build.scopes_fused);
            build.end();
            summary
        });
        sift_r3_bld_set_col_building(outer);
        done?;
        let (count, tiny, fused) = summary.unwrap_or_default();
        (*result).index_tuples += count as f64;
        sift_r3_bld_ambuild_epilogue_try(heap, index, info, result, start, &choices, tiny, fused)?;
        Ok(result)
    }
}

pub unsafe fn sift_f2_ambuild(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> *mut CIndexBuildResult {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |result| {
            *result = build_index(heap, index, info)?;
            Ok(())
        })
    }
}

pub unsafe extern "C" fn sift_f2_ambuildempty(index: *mut HostRel) {
    unsafe { pg_global::result(|| sift_r3_bld_ambuildempty_try(index)) };
}

pub unsafe fn sift_f2_forget_file(rel: *mut HostRel) {
    unsafe { pg_global::result(|| sift_r3_bld_forget_file_try(rel)) };
}
