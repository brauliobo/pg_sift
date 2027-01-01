//! Links the stored granules of the sources to the merged part, and writes or builds again those that do not hold.
use super::inputs::{Corrections, MergeInputs};
use super::lookups::LookupCheck;
use super::{PreaggMergeJob, moved};
use crate::f2::consts::{
    SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS, SIFT_DERIVED_PAYLOAD_SLICE,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_LOOKUP_REFS,
    SIFT_DERIVED_PART_PARTIALS, SIFT_PREAGG_GRANULE, f2c_phase_visit,
};
use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
use crate::host::{
    SiftDepsWriterCopySlotArgs, UncommittedGuard, sift_deps_writer_begin, sift_deps_writer_copy_slot,
    sift_deps_writer_finish, sift_derived_list_assemble, sift_rdep_builder_free, sift_rdep_builder_init,
};
use crate::preagg::api::abi::{certify_list_header, preagg_batch_target};
use crate::preagg::api::build_cube::build_cubes;
use crate::preagg::api::cd_stamp::deletes_aligned;
use crate::preagg::corr::SiftPreaggCorrFilterC;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedRecord};
use crate::preagg::lookup::deps::{SiftDerivedListPart, sift_lookup_spec_sig};
use crate::preagg::lookup::orch::{sift_derived_list_view_cache, sift_host_lookup_cache_reset_scratch};
use crate::preagg::payload::{Payload, PayloadSection};
use crate::shared::{CDerivedListHdr, CSecInput, CSiftCompactLineageGran, LookupView};
use core::mem::MaybeUninit;
use core::ops::Range;
use core::ptr;
use sift_f2_preagg::merge_plan::{
    COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES, CarriedRunCandidate, CoalesceGroup,
    SMALL_PAYLOAD_REPACK_MIN_COUNT, carried_run_coalesce_allowed, carried_run_est_bytes, is_small_payload_fragmented,
    plan_carried_run_coalesce,
};
use sift_f2_preagg::merge_runs_exec::{
    DerivedRecMeta, LookupState, MergeRunHost, MergeRunPlanOpts, PlannedGranRun, build_gran_runs,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::externs::sift_format_write_ceiling;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_f2_storage::storage::l0::rdep::SiftRdepBuilder;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_fail_relink_rewrite: core::ffi::c_int;
}

const PHASE_REWRITE: u32 = 64;
const PHASE_RELINK: u32 = 65;

/// Granules of the merged part that follow each other in one stored payload too, or that have to be built.
#[derive(Clone, Copy)]
struct GranuleRun {
    plan: PlannedGranRun,
    record: SiftDerivedRecord,
    /// The record of the payload that was written for them.
    written: Option<SiftDerivedRecord>,
}

impl GranuleRun {
    /// Their place in the merged part.
    const fn granules(&self) -> Range<u32> {
        self.plan.out_gran..self.plan.out_gran + self.plan.span
    }

    const fn has(&self, flag: u32) -> bool {
        self.record.link.flags & flag != 0
    }

    /// `span` granules from the one at `skip` on, which need no correction.
    const fn uncorrected(mut self, skip: u32, span: u32) -> Self {
        let plan = &mut self.plan;
        plan.out_gran += skip;
        plan.slot_off += skip;
        plan.src_gran += skip;
        plan.span = span;
        (plan.needs_corr, plan.apply_dv, plan.apply_cd) = (false, false, false);
        self
    }

    fn correction(&self) -> SiftPreaggCorrFilterC {
        let plan = &self.plan;
        SiftPreaggCorrFilterC {
            src_gen: plan.src_gen,
            gran_lo: plan.src_gran,
            gran_hi: plan.src_gran + plan.span,
            out_base: 0,
            apply_dv: plan.apply_dv,
            apply_cd: plan.apply_cd,
            reject_dv: plan.apply_dv && self.has(SIFT_DERIVED_BATCH_CD),
            _pad0: 0,
        }
    }

    fn joinable(&self) -> CarriedRunCandidate {
        let part = &self.record.part;
        CarriedRunCandidate {
            eligible: !self.plan.dirty
                && !self.plan.needs_rewrite
                && self.record.link.derived_gen != 0
                && part.ngranules == 1
                && self.plan.span == 1
                && !self.has(SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_HAS_WHERE_EXC),
            base_dict_ref: self.has(SIFT_DERIVED_BASE_DICT_REF),
            span: self.plan.span,
            est_bytes: carried_run_est_bytes(part.nbytes, part.ngranules, self.plan.span),
        }
    }
}

/// Answers the questions of the run planner from the stored records of the merged sources.
struct StoredRuns<'j, 'a> {
    job: &'j PreaggMergeJob<'a>,
    lookups: Option<LookupCheck<'a>>,
    records: Vec<SiftDerivedRecord>,
}

impl MergeRunHost for StoredRuns<'_, '_> {
    fn find_record(&mut self, src_gen: u64, sg: u32) -> Result<Option<(usize, DerivedRecMeta)>, SiftError> {
        let Some((_, record)) = self.job.previous.find_granule(src_gen, sg)? else {
            return Ok(None);
        };
        let range = record.payload_range();
        let meta = DerivedRecMeta {
            flags: record.link.flags,
            src_dv_gen: record.link.src_dv_gen,
            src_ndead: record.link.src_ndead,
            part_ngranules: record.part.ngranules,
            is_slice: record.is_slice(),
            payload_id: range.payload_id,
            logical_start: range.logical_start,
            physical_start: range.physical_start,
            range_len: range.len,
        };
        self.records.push(record);
        Ok(Some((self.records.len() - 1, meta)))
    }

    fn check_dv_aligned(&mut self, si: u32) -> Result<bool, SiftError> {
        let source = &self.job.lineage.sources[si as usize];
        // SAFETY: the index is open.
        unsafe { deletes_aligned(&*self.job.cubes.index.as_ptr(), self.job.previous, source) }
    }

    fn check_lookup_slot(&mut self, rec_slot: usize, phys_off: u32) -> Result<LookupState, SiftError> {
        let Some(lookups) = &mut self.lookups else {
            return Ok(LookupState::Unusable);
        };
        // SAFETY: the record is one of the index.
        unsafe { lookups.state(&self.records[rec_slot], phys_off) }
    }

    fn check_cd_folded(
        &mut self,
        rec_slot: usize,
        si: u32,
        src_base: u32,
        sg: u32,
        span: u32,
        dv_aligned: bool,
    ) -> Result<bool, SiftError> {
        let (record, source) = (&self.records[rec_slot], &self.job.lineage.sources[si as usize]);
        // SAFETY: the record is one of the index.
        unsafe { self.job.folded.matches(record, source, src_base, sg..sg + span, dv_aligned) }
    }

    fn check_dict_remap(&mut self, si: u32) -> Result<Option<bool>, SiftError> {
        let mut needs_remap = false;
        for leaf in self.job.dict_leaves() {
            match self.job.lineage.codes(si, leaf) {
                super::DictMapLookup::Identity => (),
                super::DictMapLookup::Unmapped => return Ok(None),
                super::DictMapLookup::Mapped { .. } => needs_remap = true,
            }
        }
        Ok(Some(needs_remap))
    }
}

struct Relink<'j, 'a> {
    job: &'j PreaggMergeJob<'a>,
    /// The lookup tables that the refresh sees.
    view: Option<LookupView<'a>>,
    budget: u64,
}

/// Appends a record for each granule of the merged part. Returns `false`, with nothing appended, if the stored
/// payloads cannot be used.
///
/// # Safety
/// The relations of the job are open, and `build` is a refresh of its index.
pub(super) unsafe fn relink<'a, 'b: 'a>(
    job: &PreaggMergeJob<'a>,
    build: &mut SiftDerivedBuild<'b>,
) -> Result<bool, SiftError> {
    f2c_phase_visit(PHASE_RELINK as i32);
    let relink = Relink { job, view: build.lookup_view, budget: build.budget };
    let Some(granules) = job.granule_map()? else {
        return Ok(false);
    };
    let mut scratch = PgMemCtx::growing(job.cx, c"sift preagg relink")?;
    // SAFETY: the caller upholds the same contract.
    unsafe {
        let Some(mut runs) = relink.plan(granules)? else {
            return Ok(false);
        };
        if runs.iter().any(|run| run.plan.needs_rewrite) && !relink.rewrite(&mut runs, &mut scratch, build)? {
            return Ok(false);
        }
        let groups = relink.groups_to_join(&runs);
        let (mut groups, mut at) = (groups.iter().peekable(), 0);
        while let Some(run) = runs.get(at) {
            if let Some(group) = groups.next_if(|group| group.start == at)
                && let Some(record) = relink.write(&runs[group.start..group.end], &mut scratch, &mut build.guard)?
            {
                append_written(&record, build)?;
                at = group.end;
                continue;
            }
            match &run.written {
                _ if run.plan.dirty => relink.build_again(run, granules, &mut scratch, build)?,
                Some(record) => append_written(record, build)?,
                None => relink.carry(run, build)?,
            }
            at += 1;
        }
    }
    Ok(true)
}

fn append_written(record: &SiftDerivedRecord, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> {
    build.append(record, false)?;
    build.count_copied_rows(record.part.nrows);
    Ok(())
}

impl<'a> Relink<'_, 'a> {
    /// Cuts the part into runs. Returns `None` if the stored summaries of the sources cannot be used.
    unsafe fn plan(&self, granules: &[CSiftCompactLineageGran]) -> Result<Option<Vec<GranuleRun>>, SiftError> {
        let job = self.job;
        let opts = MergeRunPlanOpts {
            has_lookup: job.has_lookup(),
            has_corrs_complete: job.corrections.is_some_and(|corrections| corrections.complete),
            relevant_fold: job.folded.is_relevant(),
            spec_att_bloom: job.cubes.spec.att_bloom,
            // SAFETY: a setting of this backend.
            write_ceiling: unsafe { sift_format_write_ceiling },
        };
        // SAFETY: the caller upholds the same contract.
        let lookups = if opts.has_lookup { LookupCheck::open(job, self.view)? } else { None };
        let mut stored = StoredRuns { job, lookups, records: Vec::new() };
        let blooms = job.lineage.blooms().filter(|blooms| blooms.len() == granules.len());
        let plans = build_gran_runs(&mut stored, job.lineage.sources, granules, blooms, job.folded.states(), opts)?;
        let run = |plan: PlannedGranRun| {
            let record = plan.rec_slot.map_or_else(SiftDerivedRecord::default, |at| stored.records[at]);
            GranuleRun { plan, record, written: None }
        };
        Ok(plans.map(|plans| plans.into_iter().map(run).collect()))
    }

    /// Writes the runs that cannot be linked as they are. Blocks are given back unless all of them are written.
    unsafe fn rewrite(
        &self,
        runs: &mut [GranuleRun],
        scratch: &mut PgMemCtx<'_>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        // SAFETY: the index is open, and the guard ends here.
        let mut stage = unsafe { UncommittedGuard::new(self.job.cubes.index) };
        // SAFETY: the caller upholds the same contract.
        let written = unsafe { self.rewrite_staged(runs, scratch, &mut stage) };
        if matches!(written, Ok(true)) {
            build.guard.absorb(&mut stage)?;
        } else {
            stage.finish(false);
        }
        written
    }

    unsafe fn rewrite_staged(
        &self,
        runs: &mut [GranuleRun],
        scratch: &mut PgMemCtx<'_>,
        stage: &mut UncommittedGuard,
    ) -> Result<bool, SiftError> {
        for run in runs.iter_mut().filter(|run| !run.plan.dirty && run.plan.needs_rewrite) {
            #[cfg(feature = "testing")]
            // SAFETY: a setting of this backend.
            if (1..=run.plan.out_gran as core::ffi::c_int + 1).contains(&unsafe { sift_test_fail_relink_rewrite }) {
                return Ok(false);
            }
            // SAFETY: the caller upholds the same contract.
            run.written = unsafe { self.write(core::slice::from_ref(run), scratch, stage) }?;
            if run.written.is_none() {
                if !run.plan.needs_corr {
                    return Ok(false);
                }
                run.plan.dirty = true;
            }
        }
        Ok(true)
    }

    /// Chooses the neighboring small payloads to store together.
    fn groups_to_join(&self, runs: &[GranuleRun]) -> Vec<CoalesceGroup> {
        let ncond_streams = self.job.cubes.spec.ncond_streams.max(0) as usize;
        if !carried_run_coalesce_allowed(ncond_streams, self.job.has_lookup(), self.view.is_some())
            || runs.len() < SMALL_PAYLOAD_REPACK_MIN_COUNT
        {
            return Vec::new();
        }
        let candidates: Vec<_> = runs.iter().map(GranuleRun::joinable).collect();
        let small = candidates.iter().filter(|run| run.eligible && run.est_bytes < COALESCE_RUN_MAX_BYTES);
        let (count, bytes) = small.fold((0, 0_u64), |(n, sum), run| (n + 1, sum.saturating_add(run.est_bytes)));
        if !is_small_payload_fragmented(count, bytes) {
            return Vec::new();
        }
        let target = preagg_batch_target(self.budget);
        plan_carried_run_coalesce(&candidates, target, COALESCE_MIN_GROUP_RUNS, COALESCE_RUN_MAX_BYTES)
    }

    /// Links the stored granules of a run.
    fn carry(&self, run: &GranuleRun, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> {
        let mut record = moved(&run.record, self.job.cubes.part);
        if run.plan.src_gran != record.granule || run.plan.span != record.granule_span() {
            record.part.nrows = self.job.rows(run.granules())?;
            let _ = record.cut(run.plan.src_gran, run.plan.span, false);
            record.link.flags |= SIFT_DERIVED_BATCH_DV;
        }
        record.granule = run.plan.out_gran;
        if let Some(view) = self.view {
            record.lookup_stamp = view.stamps();
            record.link.flags |= SIFT_DERIVED_LOOKUP_STAMPS;
        }
        build.append(&record, true)?;
        build.count_carried_rows(record.part.nrows);
        Ok(())
    }

    /// Reads the rows of a run again, without a limit for the step. Granules that only their neighbors keep from
    /// being used are written instead.
    unsafe fn build_again(
        &self,
        run: &GranuleRun,
        granules: &[CSiftCompactLineageGran],
        scratch: &mut PgMemCtx<'_>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let limits = (build.scan_cap, build.no_yield);
        (build.scan_cap, build.no_yield) = (0, true);
        let correctable = run.plan.span > 1 && (self.job.folded.is_relevant() || run.plan.apply_dv);
        // SAFETY: the caller upholds the same contract.
        let built = unsafe {
            if run.plan.needs_corr && correctable {
                self.build_changed(run, granules, scratch, build)
            } else {
                build_cubes(&self.job.cubes.only(run.granules()), build)
            }
        };
        (build.scan_cap, build.no_yield) = limits;
        built
    }

    unsafe fn build_changed(
        &self,
        run: &GranuleRun,
        granules: &[CSiftCompactLineageGran],
        scratch: &mut PgMemCtx<'_>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let (job, plan) = (self.job, &run.plan);
        let (source, first_slot) = (&job.lineage.sources[plan.src_idx as usize], job.lineage.first_slot(plan.src_idx));
        let is_clean = |at: u32| {
            let flags = granules[(plan.out_gran + at) as usize].flags;
            // SAFETY: the record is one of the index.
            unsafe { job.folded.clean(&run.record, source, flags, first_slot, plan.src_gran + at, plan.apply_dv) }
        };
        let clean = (0..plan.span).map(is_clean).collect::<Result<Vec<_>, _>>()?;
        let mut at = 0;
        for alike in clean.chunk_by(|a, b| a == b) {
            let some = run.uncorrected(at, alike.len() as u32);
            // SAFETY: the caller upholds the same contract.
            unsafe {
                let written = if alike[0] { self.write(&[some], scratch, &mut build.guard)? } else { None };
                match written {
                    Some(record) => append_written(&record, build)?,
                    None => build_cubes(&job.cubes.only(some.granules()), build)?,
                }
            }
            at += alike.len() as u32;
        }
        Ok(())
    }

    /// Writes the granules of runs that follow each other into one payload. Returns `None` if that is not possible.
    unsafe fn write(
        &self,
        runs: &[GranuleRun],
        scratch: &mut PgMemCtx<'_>,
        blocks: &mut UncommittedGuard,
    ) -> Result<Option<SiftDerivedRecord>, SiftError> {
        let cx = scratch.mcxt();
        // SAFETY: the caller upholds the same contract.
        let written = cx.switch(|| guard(|| unsafe { self.write_in(cx, runs, blocks) }))??;
        scratch.reset()?;
        Ok(written)
    }

    /// # Safety
    /// Here and below: `cx` is current, and a guard catches the errors that PostgreSQL raises.
    unsafe fn write_in(
        &self,
        cx: McxtRef<'_>,
        runs: &[GranuleRun],
        blocks: &mut UncommittedGuard,
    ) -> Result<Option<SiftDerivedRecord>, SiftError> {
        sift_host_preagg_check_interrupts();
        f2c_phase_visit(PHASE_REWRITE as i32);
        let (job, first) = (self.job, &runs[0]);
        let (index, spec) = (job.cubes.index, job.cubes.spec);
        let (alone, base_dicts) = (runs.len() == 1, first.has(SIFT_DERIVED_BASE_DICT_REF));
        if spec.ncond_streams > 0 || (first.plan.needs_corr && job.has_lookup()) {
            return Ok(None);
        }
        // SAFETY: the caller upholds the same contract, and the records are those of the index.
        unsafe {
            let mut inputs = MergeInputs::open(cx, index, spec, runs.iter().map(|run| &run.record.part))?;
            let lists = if job.has_lookup() { inputs.open_lists()? } else { None };
            let summaries = match lists {
                Some(lists) => inputs.summaries_of(lists)?,
                None if job.has_lookup() => return Ok(None),
                None => inputs.open_summaries(|at| {
                    let partials = runs[at].has(SIFT_DERIVED_PART_PARTIALS);
                    if partials { SiftSectionTag::SecPreaggRollup } else { SiftSectionTag::SecPreagg }
                })?,
            };
            let has_dicts = if base_dicts {
                (alone || !inputs.has_images()) && inputs.take_base_dicts(job, |at| runs[at].plan.src_idx)?
            } else if alone {
                inputs.keep_dicts()?
            } else {
                inputs.unite_dicts()?
            };
            let has_list_dicts = match lists {
                Some(lists) => inputs.unite_list_dicts(lists)?,
                None => true,
            };
            if !has_dicts || !has_list_dicts {
                return Ok(None);
            }
            let filter = [first.correction()];
            let corrections =
                job.corrections.filter(|_| first.plan.needs_corr).map(|rows| Corrections { rows, filters: &filter });
            let slots = |at: usize| {
                let plan: &PlannedGranRun = &runs[at].plan;
                plan.slot_off..plan.slot_off + plan.span
            };
            let Some(summary) = inputs.merge(summaries, slots, SIFT_PREAGG_GRANULE as u8, corrections)? else {
                return Ok(None);
            };
            let last = runs[runs.len() - 1].granules().end;
            let (granules, mut deps, mut flags) = (first.plan.out_gran..last, None, SIFT_DERIVED_BATCH_DV);
            let mut payload = match lists {
                None => Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, summary)),
                Some(lists) => {
                    let Some(moved) = self.move_lists(runs, lists, &inputs, summary)? else {
                        return Ok(None);
                    };
                    (deps, flags) = (moved.deps, flags | if moved.has_refs { SIFT_DERIVED_LOOKUP_REFS } else { 0 });
                    Payload::new(moved.list)
                }
            };
            if let Some(deps) = deps {
                payload.push(deps);
            }
            if !base_dicts && alone {
                payload.push_copy(index, inputs.parts()[0], SiftSectionTag::SecDicts)?;
            } else if !base_dicts {
                inputs.push_dicts(&mut payload)?;
            }
            let mut record = moved(&first.record, job.cubes.part);
            record.link.flags &= !(SIFT_DERIVED_LOOKUP_REFS
                | SIFT_DERIVED_LOOKUP_STAMPS
                | SIFT_DERIVED_BATCH_CD
                | SIFT_DERIVED_PAYLOAD_SLICE
                | SIFT_DERIVED_GRANULE_PAYLOAD
                | SIFT_DERIVED_PART_PARTIALS);
            record.link.flags |= flags;
            (record.granule, record.payload_slice) = (granules.start, 0);
            let shape = job.shape(job.rows(granules.clone())?, granules.len() as u32);
            payload.relink(index, shape, &mut record, blocks)?;
            if let Some(deps) = deps {
                deps.close()?;
            }
            Ok(Some(record))
        }
    }

    /// Makes one list of those of the runs, with the merged `summary`.
    unsafe fn move_lists<'s>(
        &self,
        runs: &[GranuleRun],
        lists: &[&SiftDerivedListPart],
        inputs: &MergeInputs<'s>,
        summary: &[u8],
    ) -> Result<Option<MovedList<'s>>, SiftError> {
        let spec = self.job.cubes.spec;
        let recomputes = runs.iter().any(|run| run.plan.route_changed);
        let mut cache = ptr::null_mut();
        let mut hdr = lists[0].hdr;
        hdr.flags &= !(2 | 1);
        // SAFETY: the caller upholds the same contract.
        unsafe {
            if recomputes {
                let (source, view) = (ptr::from_ref(&spec.lookup).cast(), self.view.map(|v| v.handle).as_ptr());
                cache = sift_derived_list_view_cache(source, spec.plan.ncols, view);
                if cache.is_null() {
                    return Ok(None);
                }
            }
            match self.view {
                Some(view) => hdr.set_stamps(&view.stamps()),
                None => certify_list_header(&mut hdr, Some(self.job.previous), &runs[0].record),
            }
            let mut list = CSecInput { tag: SiftSectionTag::SecDerivedList as u16, ..CSecInput::default() };
            let dicts =
                inputs.derived_dicts().map(|d| d.cast::<sift_pg_f2_storage::storage::abi::base::CDictEnc>().as_ref());
            let condition = lists[0].where_str.as_ref().map(|s| core::ffi::CStr::from_ptr(s));
            let Some(bytes) = sift_derived_list_assemble(&hdr, condition, dicts, &summary)? else { return Ok(None) };
            list.len = bytes.len() as u64;
            list.data = bytes.into_raw().cast();
            let Some(list) = PayloadSection::from_input(list) else {
                return Ok(None);
            };
            let (deps, has_refs) = self.move_deps(runs, lists, &hdr, cache.as_ref());
            Ok(Some(MovedList { list, deps, has_refs }))
        }
    }

    /// Makes the section of what the granules of the runs depend on. Says also whether any key has some.
    unsafe fn move_deps<'s>(
        &self,
        runs: &[GranuleRun],
        lists: &[&SiftDerivedListPart],
        hdr: &CDerivedListHdr,
        cache: Option<&sift_abi::HostLookupCache>,
    ) -> (Option<PayloadSection<'s>>, bool) {
        let ngranules = runs.iter().map(|run| run.plan.span).sum();
        let spec_sig = sift_lookup_spec_sig(hdr.lk_attr_attnum, hdr.lk_key_attnum[0], hdr.lk_key_attnum[1]);
        let mut reverse = MaybeUninit::<SiftRdepBuilder>::uninit();
        let rdep = reverse.as_mut_ptr();
        let (mut deps, mut has_refs, mut dst_g) = (CSecInput::default(), false, 0);
        // SAFETY: the first call fills the builder, and the writer lives until its section is closed.
        unsafe {
            let cx = McxtRef::from_raw(ptr::null_mut());
            rdep.write(sift_rdep_builder_init(Some(cx), (8_u64 << 20).min(self.budget / 4) * 2));
            let w = sift_deps_writer_begin(ngranules, hdr, self.budget);
            if let Some(w) = w.as_mut() {
                for (run, &src) in runs.iter().zip(lists) {
                    for src_g in run.plan.slot_off..run.plan.slot_off + run.plan.span {
                        let recompute_routes = run.plan.route_changed;
                        sift_deps_writer_copy_slot(SiftDepsWriterCopySlotArgs {
                            w,
                            dst_g,
                            src,
                            src_g,
                            cache,
                            spec_sig,
                            rdep: &mut *rdep,
                            recompute_routes,
                        });
                        if let Some(cache) = cache {
                            sift_host_lookup_cache_reset_scratch(cache.as_ptr());
                        }
                        dst_g += 1;
                    }
                }
            }
            sift_deps_writer_finish(w, ngranules, rdep, &mut deps, &mut has_refs);
            sift_rdep_builder_free(&mut *rdep);
            (PayloadSection::from_input(deps), has_refs)
        }
    }
}

/// The sections of a list that was put together from stored ones.
struct MovedList<'s> {
    list: PayloadSection<'s>,
    deps: Option<PayloadSection<'s>>,
    has_refs: bool,
}
