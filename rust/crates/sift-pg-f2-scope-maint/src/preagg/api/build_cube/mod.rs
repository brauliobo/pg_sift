//! Makes the summaries of granules of a base part: carries those that still hold and reads the rest again.
use self::carry::{Carried, Prior, PriorCubes, scattered_payloads};
use super::super::dict::dict_enc_string;
use super::super::distinct::SiftDictEnc;
use super::super::images::Images;
use super::super::part::derived_list_link_flags;
use super::super::payload::{PayloadSection, PayloadShape, open_payload};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::super::stream::CubeStream;
use super::CPreaggSectionOpener;
use super::abi::{CDerivedBase, CPart, CPreaggIndexSpec, CPreaggPartInput, CSiftColRemap, preagg_batch_target};
use super::am::sift_preagg_packed_dv;
use super::build_idx::{CubeSections, CubeSource};
use super::build_read::{ReadColumns, sift_preagg_add_granule, sift_preagg_part_dicts};
use super::cd_stamp::{part_deletes, sift_preagg_cd_begin, sift_preagg_rollup_partials};
use super::delta_merge::sift_preagg_plan_keeps_fact_lists;
use super::engine_v2::{
    bms_is_member, sift_preagg_v2_begin, sift_preagg_v2_finish_ng, sift_preagg_v2_grow, sift_preagg_v2_remap_images,
};
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD};
use crate::f2::preagg::common::{
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_PART_PARTIALS,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, sift_col_delta_part_map_free,
    sift_part_granule_dir, sift_part_open_desc,
};
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::pdl::derived_par::RangeStage;
use crate::f2::preagg::pdl::derived_run::sift_derived_predicate_begin;
use crate::f2::preagg::pdl::preagg::{load_column_deltas, sift_host_preagg_check_interrupts};
use crate::host::{
    sift_derived_list_abort, sift_derived_list_begin_on_view, sift_derived_list_build_granule_current,
    sift_derived_list_copy_granule_remap, sift_derived_list_finish, sift_derived_list_remap_granule,
    sift_derived_list_set_deps_out, sift_derived_list_used, sift_maint_step_lock_waiter, sift_preagg_v2_copy_granule,
    sift_preagg_v2_stage_granules,
};
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::shared::{CPreaggBudget, CPreaggBuild, CSecInput, MapKey, SiftDerivedListBuild, SiftPartDesc};
use core::cell::Cell;
use core::ffi::c_int;
use core::ops::Range;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_preagg::cd_stamp::CdDigest;
use sift_f2_preagg::merge_plan::Repack;
use sift_f2_preagg::ops_abi_types::PreaggRange;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;

mod carry;

type OpenPart<'c> = (*const CSiftPart, &'c [CSiftGranuleDesc], *const CSiftColRemap);

/// The granules of a base part whose summaries a refresh asks for.
#[derive(Clone, Copy)]
pub(crate) struct CubeJob<'a> {
    pub heap: *mut HostRel,
    pub index: &'a HostRel,
    pub base: &'a CDerivedBase,
    pub spec: &'a CPreaggIndexSpec,
    pub part: &'a SiftPartDesc,
    pub part_id: u32,
    /// What each record says about the part.
    pub record: SiftDerivedRecord,
    pub first: u32,
    pub end: u32,
    /// Where a participant leaves its summary, instead of writing it.
    pub stage: Option<&'a RangeStage<'a>>,
}

impl<'a> CubeJob<'a> {
    /// All granules of `source`.
    pub(crate) fn new(
        heap: *mut HostRel,
        index: &'a HostRel,
        base: &'a CDerivedBase,
        spec: &'a CPreaggIndexSpec,
        source: &'a SiftDerivedSourcePart,
    ) -> Self {
        let part = &source.part;
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = part.part_gen;
        if part.dv_blk != INVALID_BLOCK_NUMBER {
            record.link.src_dv_gen = part.dv_gen;
            if part.flags & SIFT_PART_FLAG_DV_SETTLED as u16 == 0 {
                record.link.flags = SIFT_DERIVED_UNSETTLED_DV;
            } else {
                record.link.src_ndead = part.ndead as u32;
            }
        }
        let (part_id, end) = (source.part_id, part.ngranules);
        Self { heap, index, base, spec, part, part_id, record, first: 0, end, stage: None }
    }

    pub(crate) const fn only(self, granules: Range<u32>) -> Self {
        Self { first: granules.start, end: granules.end, ..self }
    }

    pub(crate) const fn staged(self, stage: &'a RangeStage<'a>) -> Self {
        Self { stage: Some(stage), ..self }
    }

    /// Opens the base part, with its granules and the map to where it stores its columns, if they were moved.
    ///
    /// # Safety
    /// The base is open, and `cx` is current.
    pub(super) fn open_part<'c>(self, cx: McxtRef<'c>) -> Result<OpenPart<'c>, SiftError> {
        let CubeJob { base, part, part_id, .. } = self;
        // SAFETY: the caller upholds the same contract, and the part is one of the base.
        Ok(guard(|| unsafe {
            let part = sift_part_open_desc(base.rel, part, part_id).cast_const();
            let ngranules = (*part.cast::<CPart>()).hdr().ngranules as usize;
            let remap = (*(*base.store).host).build_col_remap.map_or(ptr::null(), |remap| {
                remap(base.store.cast_const().cast(), base.rel.cast(), part.cast(), cx.as_ptr().cast())
            });
            (part, opt_slice(sift_part_granule_dir(sift_pg_base::pg::held(base.rel), &*part), ngranules), remap.cast())
        })?)
    }

    pub(super) const fn has_settled_deletes(self) -> bool {
        self.part.flags & SIFT_PART_FLAG_DV_SETTLED as u16 != 0 && self.part.dv_blk != INVALID_BLOCK_NUMBER
    }

    /// Reads the deletes of the base part, or returns `None` if it has none that are settled.
    ///
    /// # Safety
    /// The base is open, and `granules` are those of the part.
    pub(super) fn settled_deletes<'c>(
        self,
        granules: &[CSiftGranuleDesc],
    ) -> Result<Option<sift_pg_f2_storage::storage::abi::Deletes<'c>>, SiftError> {
        if !self.has_settled_deletes() {
            return Ok(None);
        }
        let rows: Vec<u16> = granules.iter().map(|granule| granule.nrows).collect();
        let base = self.base.rel;
        // SAFETY: the caller upholds the same contract. `rows` has an entry for each granule.
        let raw = guard(|| unsafe {
            crate::host::sift_dv_read(&*base, &*core::ptr::from_ref(self.part).cast(), self.part_id, &rows)
                .into_raw()
                .cast_const()
        })?;
        // SAFETY: `sift_dv_read` allocates in the current context.
        Ok(unsafe { raw.as_ref().map(|dv| sift_pg_f2_storage::storage::abi::Deletes::from_ref(dv)) })
    }
}

/// How the summaries of an index are cut into payloads.
#[derive(Clone, Copy)]
struct Layout {
    by_granule: bool,
    has_lookup: bool,
    /// A payload has the partial aggregates of each granule and a summary of them.
    partials: bool,
    /// Many granules go into one payload, up to a number of bytes.
    batch: bool,
}

/// Granules whose summaries go into one payload.
struct CubeBatch<'a> {
    start: u32,
    next: u32,
    images: Option<Images<'a>>,
    lookup: *mut SiftDerivedListBuild,
    stream: Option<CubeStream<'a>>,
    cubes: *mut CPreaggBuild,
    digests: Option<&'a mut [CdDigest]>,
    flags: u32,
    rows: u64,
    decoded_rows: u64,
    copied_rows: u64,
    complete: bool,
}

struct CubeBuilder<'a> {
    job: CubeJob<'a>,
    source: CubeSource<'a>,
    layout: Layout,
    columns: ReadColumns,
    dicts: &'a [Cell<*const SiftDictEnc>],
    opener: &'a CPreaggSectionOpener,
    granule_rows: u32,
    previous: Option<&'a SiftDerivedLedger>,
    /// The first stored record of the part, if its payloads can be used again.
    old: Option<SiftDerivedRecord>,
    /// The deletes of a stored summary that does not keep its own.
    old_deletes: Option<sift_pg_f2_storage::storage::abi::Deletes<'a>>,
    prior: Prior<'a>,
    prior_cx: PgMemCtx<'a>,
    granule_cx: PgMemCtx<'a>,
    /// Which stored payloads are too scattered to be linked once more.
    repack: Option<Repack>,
    /// Every payload is written before the next batch starts.
    slices_partials: bool,
}

crate::scope::store::pg::pg_safe_fns! {
    /// Makes the summaries of the granules of `job`, and appends their records to the ledger of `build`.
    ///
    /// # Safety
    /// The relations of the job are open, and `build` is a refresh of its index.
    pub(crate) build_cubes(job: &CubeJob<'_>, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> => {
// SAFETY: the current context outlives this call.
    let outer = { McxtRef::from_raw(ptr::null_mut()) };
    let (input, granules) = open_input(job, outer, build)?;
    // SAFETY: as above, and the input was just opened.
    {
        CubeBuilder::open(*job, input, granules, outer, build)?.run(outer, build)?;
        guard(|| {
            if !input.cd_map.is_null() {
                sift_col_delta_part_map_free(input.cd_map.cast());
            }
            sift_derived_predicate_end(input.predicate.cast_mut().cast());
        })?;
    }
    Ok(())
    };
}

/// Opens the base part of a job in the current context, with its deletes and changed columns.
fn open_input<'a>(
    job: &CubeJob<'a>,
    outer: McxtRef<'a>,
    build: &SiftDerivedBuild<'_>,
) -> Result<(&'a mut CPreaggPartInput, &'a [CSiftGranuleDesc]), SiftError> {
    let CubeJob { heap, base, spec, part: desc, part_id, .. } = *job;
    // SAFETY: the caller has the relations open, and a plan of a refresh is a snapshot of the base.
    let ((part, granules, remap), predicate, dv, cd_map) = unsafe {
        let opened = job.open_part(outer)?;
        let predicate = guard(|| sift_derived_predicate_begin(heap, spec.predicate))?;
        let snapshot = build.plan;
        let (dv, count) = (job.settled_deletes(opened.1)?, opened.1.len() as u32);
        let cd_map = load_column_deltas(&*base.rel, snapshot, part_id, desc.part_gen, count, spec.att_bloom)?;
        (opened, predicate, dv, cd_map)
    };
    let predicate = ptr::from_mut(outer.alloc(predicate)?);
    let part = part.cast();
    let dv = dv.map_or(ptr::null(), |dv| core::ptr::from_ref(dv.as_raw()));
    let input = CPreaggPartInput { base, part, remap, predicate, dv, cd_map, local_dicts: ptr::null_mut() };
    Ok((outer.alloc(input)?, granules))
}

impl<'a> CubeBuilder<'a> {
    fn open(
        job: CubeJob<'a>,
        input: &'a mut CPreaggPartInput,
        granules: &'a [CSiftGranuleDesc],
        outer: McxtRef<'a>,
        build: &SiftDerivedBuild<'a>,
    ) -> Result<Self, SiftError> {
        let CubeJob { heap, index, base, spec, part, .. } = job;
        let (by_granule, has_lookup) = (spec.granularity == SIFT_PREAGG_GRANULE as i32, !spec.lookup.decl.is_null());
        let granule_links = build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let has_partials = |old: &SiftDerivedRecord| old.link.flags & SIFT_DERIVED_PART_PARTIALS != 0;
        let span = if job.stage.is_some() { part.ngranules } else { job.end - job.first };
        // SAFETY: the caller has all of them open; the record is one of the index.
        let (previous, hdr, old, old_deletes, dicts, columns, partials) = unsafe {
            let (previous, hdr) = (build.previous, (*input.part).hdr());
            let mut old =
                previous.map(|ledger| ledger.find(part.part_gen)).transpose()?.flatten().map(|(_, record)| record);
            let partials = !by_granule
                && (has_lookup
                    || (span > 1
                        && (spec.stream_caps.summary_flags & 2 != 0
                            || sift_preagg_plan_keeps_fact_lists(&spec.plan)
                            || !input.cd_map.is_null()
                            || (spec.granularity == SIFT_PREAGG_PART as i32 && base.rel == heap)
                            || old.as_ref().is_some_and(has_partials))));
            old = old.filter(|old| {
                by_granule
                    || (partials
                        && (has_partials(old)
                            || (has_lookup && old.part.ngranules == hdr.ngranules)
                            || (granule_links && old.link.flags & SIFT_DERIVED_BATCH_DV != 0)))
            });
            let mut old_deletes = None;
            let keeps_deletes = SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV;
            if let Some(record) = old.filter(|old| old.link.derived_gen != 0 && old.link.flags & keeps_deletes == 0) {
                if by_granule {
                    let (stored, granules) = (open_payload(index, &record.part)?, granules.as_ptr());
                    let raw: *const sift_pg_f2_storage::storage::l0::delvec::CDv = guard(|| {
                        sift_preagg_packed_dv(index.as_ptr(), &record, stored, hdr.ngranules, hdr.nrows, granules)
                    })?
                    .cast_const()
                    .cast();
                    old_deletes = raw.as_ref().map(|dv| sift_pg_f2_storage::storage::abi::Deletes::from_ref(dv));
                } else {
                    old_deletes = part_deletes(&*index.as_ptr(), &record, granules)?;
                    old = old.filter(|_| record.link.src_dv_gen == 0 || old_deletes.is_some());
                }
            }
            let dicts = &*Cell::from_mut(outer.alloc_zeroed_slice(spec.plan.ncols as usize)?).as_slice_of_cells();
            input.local_dicts = sift_preagg_part_dicts(
                sift_pg_base::pg::held(base.rel),
                &*input.part.cast(),
                input.remap.as_ref(),
                spec,
                dicts,
            )?;
            let columns = guard(|| ReadColumns::new(input, spec))?;
            (previous, hdr, old, old_deletes, dicts, columns, partials)
        };
        let slices_partials = partials
            && !has_lookup
            && job.stage.is_none()
            && granule_links
            && previous.is_some_and(|ledger| ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS);
        let whole = job.first == 0 && job.end == part.ngranules;
        let repack = match previous.filter(|_| whole && old.is_some() && (by_granule || slices_partials)) {
            Some(ledger) => scattered_payloads(ledger, part.part_gen)?,
            None => None,
        };
        let opener = CPreaggSectionOpener {
            index: index.as_ptr(),
            ncols: spec.plan.ncols,
            level: part.level,
            _pad0: [0; 3],
            granule_rows: hdr.granule_rows,
            _pad1: 0,
        };
        Ok(Self {
            source: CubeSource { index, spec, part, granules, input, dicts: dicts.as_ptr().cast() },
            layout: Layout { by_granule, has_lookup, partials, batch: by_granule || has_lookup },
            columns,
            dicts,
            opener: outer.alloc(opener)?,
            granule_rows: hdr.granule_rows,
            previous,
            old,
            old_deletes,
            prior: Prior::default(),
            prior_cx: PgMemCtx::growing(outer, c"sift preagg previous payload")?,
            granule_cx: PgMemCtx::growing(outer, c"sift preagg base granule")?,
            repack: repack.map(|repack| if slices_partials { Repack::All } else { repack }),
            slices_partials,
            job,
        })
    }

    fn run(mut self, outer: McxtRef<'_>, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> {
        let mut batch_cx = PgMemCtx::growing(outer, c"sift preagg payload")?;
        let mut next = Some(self.job.first);
        while let Some(start) = next.filter(|&start| start < self.job.end) {
            // SAFETY: the guard takes the errors that PostgreSQL raises, before they leave the context.
            next = batch_cx.mcxt().switch(|| guard(|| self.advance(start, build)))??;
            batch_cx.reset()?;
        }
        Ok(())
    }

    /// Makes the records of some granules from `start` on, and returns the granule that comes next, if any does.
    ///
    /// # Safety
    /// Here and below: a guard catches the errors that PostgreSQL raises.
    fn advance(&mut self, start: u32, build: &mut SiftDerivedBuild<'_>) -> Result<Option<u32>, SiftError> {
        // SAFETY: the caller upholds the same contract.
        {
            match self.carry(start, build)? {
                Carried::Until(next) => Ok(Some(next)),
                Carried::Not(stop) => self.rebuild(start, stop, build),
            }
        }
    }

    /// Reads granules from `start` on again, at most up to `stop`, and writes the payload that they make.
    fn rebuild(
        &mut self,
        start: u32,
        mut stop: u32,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<Option<u32>, SiftError> {
        // SAFETY: the caller upholds the same contract. The context of the batch is current, and outlives it.
        unsafe {
            let mut images = None;
            if !self.source.input.local_dicts.is_null() {
                match self.reuse_images(start, stop)? {
                    Some(covered) => stop = covered,
                    None => {
                        let cx = McxtRef::from_raw(ptr::null_mut());
                        images = Some(Images::begin(cx, self.local_leaves(), self.dicts)?);
                    }
                }
            }
            let mut batch = self.begin(start, stop, images, build)?;
            if !self.fill(&mut batch, stop, build)? {
                if !batch.lookup.is_null() {
                    sift_derived_list_abort(batch.lookup.as_mut());
                }
                return Ok(None);
            }
            let Some(mut made) = self.finish(&mut batch)? else {
                self.layout.partials = false;
                return Ok(Some(start));
            };
            self.keep(&batch, &mut made, build)?;
            if let Some(partials) = made.partials {
                partials.close()?;
            }
            build.report_rows(batch.decoded_rows);
            build.count_copied_rows(batch.copied_rows);
            let one = !self.layout.batch && !self.slices_partials;
            let yields = self.job.stage.is_none() && batch.next < self.job.end && build.budget_yield(batch.next);
            Ok((!one && !yields).then_some(batch.next))
        }
    }

    fn begin(
        &self,
        start: u32,
        stop: u32,
        images: Option<Images<'a>>,
        build: &SiftDerivedBuild<'_>,
    ) -> Result<CubeBatch<'a>, SiftError> {
        let (spec, layout, count) = (self.job.spec, self.layout, stop - start);
        // SAFETY: the context of the batch is current, and outlives it.
        let cx = unsafe { McxtRef::from_raw(ptr::null_mut()) };
        let cap = match layout {
            Layout { has_lookup: true, .. } => build.budget,
            Layout { batch: true, .. } => 0,
            _ => build.budget / 2,
        };
        let mut batch = CubeBatch {
            start,
            next: start,
            images,
            lookup: ptr::null_mut(),
            stream: None,
            cubes: ptr::null_mut(),
            digests: sift_preagg_cd_begin(self.source.input.cd_map, count)?,
            flags: 0,
            rows: 0,
            decoded_rows: 0,
            copied_rows: 0,
            complete: true,
        };
        // SAFETY: the caller upholds the same contract. The budget stays in place while the builders use it.
        unsafe {
            if layout.has_lookup {
                let (source, view) = (&spec.lookup, build.lookup_view);
                let by_granule = layout.by_granule || layout.partials;
                batch.lookup =
                    sift_derived_list_begin_on_view(source, &spec.plan, count, view, by_granule, by_granule, cap);
            } else if !layout.by_granule && !layout.partials {
                let opener = batch.images.is_none().then_some(self.opener);
                batch.stream = Some(CubeStream::begin(cx, &spec.plan, cap, opener)?);
            } else {
                let room = if layout.batch { count.min(16) } else { count };
                batch.cubes = sift_preagg_v2_begin(&spec.plan, room, cx.alloc(CPreaggBudget::capped(cap))?);
                if layout.batch && !batch.cubes.is_null() {
                    sift_preagg_v2_stage_granules(&mut *batch.cubes);
                }
            }
        }
        Ok(batch)
    }

    /// Adds granules until `stop` or until the batch is full. Returns `false` if another backend waits for a lock.
    fn fill(
        &mut self,
        batch: &mut CubeBatch<'_>,
        stop: u32,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        let target = preagg_batch_target(build.budget);
        // SAFETY: the caller upholds the same contract.
        unsafe {
            while batch.next < stop {
                let granule = batch.next;
                sift_host_preagg_check_interrupts();
                if sift_maint_step_lock_waiter() {
                    return Ok(false);
                }
                if self.layout.batch && !batch.cubes.is_null() {
                    sift_preagg_v2_grow(batch.cubes, granule - batch.start + 1);
                }
                if self.old.is_some() && (self.layout.by_granule || self.layout.partials) {
                    let record = if self.links_granules() { self.stored_record(granule)? } else { self.old };
                    self.open_prior(record, batch.images.is_some(), build)?;
                }
                let digest = self.digest(granule);
                if let Some(digests) = &mut batch.digests {
                    digests[(granule - batch.start) as usize] = digest;
                }
                self.granule_cx.mcxt().switch(|| {
                    if self.copy_stored(batch, digest, build)? { Ok(()) } else { self.scan(batch, build) }
                })?;
                batch.rows += u64::from(self.source.granules[granule as usize].nrows);
                batch.next += 1;
                self.granule_cx.reset()?;
                let used = match batch.lookup.as_ref() {
                    Some(list) => sift_derived_list_used(list),
                    None => batch.cubes.as_ref().map_or(0, |cubes| (*cubes.budget).used_bytes()),
                };
                let full = used >= target || (self.job.stage.is_none() && build.budget_hit());
                if (!batch.complete && batch.stream.is_some()) || (self.layout.batch && full) {
                    break;
                }
            }
            Ok(!sift_maint_step_lock_waiter())
        }
    }

    /// Copies the stored summary of the next granule, if it still holds.
    fn copy_stored(
        &self,
        batch: &mut CubeBatch<'_>,
        digest: CdDigest,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        let (Some(record), Some(prior)) = (&self.prior.record, &self.prior.cubes) else {
            return Ok(false);
        };
        if batch.images.is_some() && batch.cubes.is_null() {
            return Ok(false);
        }
        let (granule, slot) = (batch.next, batch.next - batch.start);
        let (desc, stored_slot) = (&self.source.granules[granule as usize], record.payload_range().slot(granule));
        // SAFETY: the caller upholds the same contract, and the payload has the granule.
        unsafe {
            if !self.has_same_rows(prior, record, granule, digest)? {
                return Ok(false);
            }
            let is_current = prior.lookup.is_null()
                || prior.lookup_current
                || sift_derived_list_build_granule_current(&*batch.lookup, &*prior.lookup, stored_slot);
            if is_current {
                batch.complete &= self.copy_cubes(batch, prior, stored_slot);
            } else if !batch.lookup.is_null()
                && (*prior.lookup).has_raw_cube
                && sift_derived_list_remap_granule(
                    &mut *batch.lookup,
                    &*prior.lookup,
                    stored_slot,
                    slot,
                    &*ptr::from_ref(desc).cast(),
                )
            {
                build.scanned_bytes += u64::from(desc.data_len);
            } else {
                return Ok(false);
            }
        }
        batch.flags |= record.link.flags & SIFT_DERIVED_HAS_WHERE_EXC;
        batch.copied_rows += u64::from(desc.nrows);
        count_reused(1);
        Ok(true)
    }

    fn copy_cubes(&self, batch: &mut CubeBatch<'_>, prior: &PriorCubes<'_>, stored_slot: u32) -> bool {
        let (desc, slot) = (&self.source.granules[batch.next as usize], batch.next - batch.start);
        // SAFETY: the caller upholds the same contract.
        unsafe {
            if !batch.lookup.is_null() {
                return sift_derived_list_copy_granule_remap(
                    &mut *batch.lookup,
                    &*prior.lookup,
                    sift_pg_base::guard::opt_slice(prior.section.cast(), (*prior.cubes).sec_len as usize),
                    stored_slot,
                    slot,
                    &*ptr::from_ref(desc).cast(),
                    |_, _| None,
                    !prior.lookup_current,
                );
            }
            let (local, ncols) = (self.source.input.local_dicts, self.job.spec.plan.ncols);
            let (cubes, images) = (batch.cubes, &mut batch.images);
            let has_images = images.is_some();
            let mut remap = |leaf: c_int, key| {
                if !(0..ncols).contains(&leaf) || !bms_is_member(leaf, local.cast_const().cast()) {
                    return Ok(Some(key));
                }
                let dict = prior.dicts.and_then(|dicts| dicts[leaf as usize].as_ref());
                let string = dict.and_then(|dict| dict_enc_string(dict, key as u32));
                let code = string.and_then(|string| images.as_mut()?.intern(leaf as usize, string));
                Ok(code.map(i64::from))
            };
            let map_key = has_images.then_some(&mut remap as &mut MapKey<'_>);
            crate::pg_result_val(self.job.index.as_ptr().cast::<sift_abi::HostRel>().as_ref(), || {
                let granule = &*ptr::from_ref(desc).cast();
                sift_preagg_v2_copy_granule(
                    &mut *cubes,
                    &*prior.cubes,
                    sift_pg_base::guard::opt_slice(prior.section.cast(), (*prior.cubes).sec_len as usize),
                    stored_slot,
                    slot,
                    granule,
                    map_key,
                )
            })
        }
    }

    /// Summarizes the rows of the next granule.
    fn scan(&self, batch: &mut CubeBatch<'_>, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> {
        let desc = &self.source.granules[batch.next as usize];
        // SAFETY: the caller upholds the same contract; `sift_preagg_refresh_stats` is a backend counter.
        unsafe {
            batch.complete &= sift_preagg_add_granule(
                batch.cubes,
                batch.stream.as_mut(),
                batch.lookup,
                batch.next,
                batch.next - batch.start,
                desc,
                self.source.input,
                self.job.spec,
                &self.columns,
                self.source.dicts,
                batch.images.as_mut(),
            )?;
            let rows = u64::from(desc.nrows);
            build.granules_read += 1;
            build.base_rows_rescanned += rows;
            build.scanned_bytes += u64::from(desc.data_len);
            batch.decoded_rows += rows;
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_rows_rescanned += rows as i64;
            }
        }
        Ok(())
    }

    /// The columns whose strings are collected while the part is read.
    fn local_leaves(&self) -> impl Iterator<Item = usize> + use<'a> {
        // SAFETY: the set belongs to the input.
        unsafe { bms_iter(self.source.input.local_dicts.cast_const().cast()) }.map(|leaf| leaf as usize)
    }

    /// Makes the sections of a batch. Returns `None` if they have to be made again without partial aggregates.
    fn finish(&self, batch: &mut CubeBatch<'a>) -> Result<Option<CubeSections<'a>>, SiftError> {
        let (mut made, count, ncols) = (CubeSections::default(), batch.next - batch.start, self.job.spec.plan.ncols);
        let has_images = batch.images.is_some();
        if let Some(images) = batch.images.take() {
            images.finish(self.local_leaves(), self.dicts)?;
        }
        // SAFETY: the caller upholds the same contract. The sections are in the context of the batch.
        unsafe {
            let images = if has_images { self.source.dicts } else { ptr::null() };
            if !batch.lookup.is_null() {
                let (mut deps, mut raw, mut has_refs, mut len) = (CSecInput::default(), CSecInput::default(), false, 0);
                sift_derived_list_set_deps_out(batch.lookup.as_mut(), &mut deps, Some(&mut raw), &mut has_refs);
                let list = sift_derived_list_finish(batch.lookup, count, images, &mut len).cast_const();
                if !list.is_null() {
                    let list = opt_slice(list.cast::<u8>(), len as usize);
                    made.summary = Some(PayloadSection::new(SiftSectionTag::SecDerivedList, list));
                }
                (made.partials, made.raw) = (PayloadSection::from_input(deps), PayloadSection::from_input(raw));
                batch.flags |= derived_list_link_flags(list.cast::<crate::shared::CDerivedListHdr>().as_ref());
                batch.flags |= if has_refs { SIFT_DERIVED_LOOKUP_REFS } else { 0 };
            } else if let Some(stream) = batch.stream.as_mut().filter(|_| batch.complete) {
                let summary = stream.finish(self.source.dicts, has_images)?;
                made.summary = summary.map(|bytes| PayloadSection::new(SiftSectionTag::SecPreagg, bytes));
            } else if !batch.cubes.is_null()
                && (batch.complete || self.layout.by_granule)
                && (!has_images
                    || sift_preagg_v2_remap_images(
                        &mut *batch.cubes,
                        count,
                        opt_slice(self.source.dicts, ncols.max(0) as usize),
                    ))
            {
                let whole = batch.start == 0 && batch.next == self.job.part.ngranules && count > 1;
                let cubes = sift_preagg_v2_finish_ng(batch.cubes, count);
                if self.layout.partials && (self.job.stage.is_some() || whole) {
                    made.partials = cubes.map(|bytes| PayloadSection::new(SiftSectionTag::SecPreaggRollup, bytes));
                } else {
                    made.summary = cubes.map(|bytes| PayloadSection::new(SiftSectionTag::SecPreagg, bytes));
                }
            } else if self.layout.partials && !batch.complete {
                return Ok(None);
            }
        }
        Ok(Some(made))
    }

    /// Makes the summary of partial aggregates, or drops both if they have none.
    fn roll_up(&self, made: &mut CubeSections<'_>, ngranules: u32, rows: u64) {
        let partials = made.partials.filter(|partials| partials.is(SiftSectionTag::SecPreaggRollup));
        let Some(partials) = partials.filter(|_| made.summary.is_none()) else {
            return;
        };
        let (level, ncols) = (u16::from(self.job.part.level), self.job.spec.plan.ncols);
        let shape = PayloadShape { level, ncols, rows, ngranules, granule_rows: self.granule_rows };
        let bytes = partials.bytes().unwrap_or_default();
        // SAFETY: the caller upholds the same contract.
        let summary = unsafe {
            sift_preagg_rollup_partials(
                sift_pg_base::pg::held(self.job.index.as_ptr()),
                self.source.dicts,
                shape,
                bytes,
            )
        };
        made.summary = summary.map(|bytes| PayloadSection::new(SiftSectionTag::SecPreagg, bytes));
        made.partials = made.summary.and(made.partials);
    }

    /// Leaves the sections of a batch for the leader, or writes them.
    fn keep(
        &self,
        batch: &CubeBatch<'_>,
        made: &mut CubeSections<'_>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let (count, rows) = (batch.next - batch.start, batch.rows);
        // SAFETY: the caller upholds the same contract.
        unsafe {
            if self.job.stage.is_none() {
                self.roll_up(made, count, rows);
            }
            let partials = made.partials.and_then(|partials| partials.bytes());
            let mut record = self.job.record;
            record.granule = batch.start;
            record.link.flags |= batch.flags;
            let lacks_strings =
                !self.source.input.local_dicts.is_null() && made.summary.is_none() && partials.is_none();
            if !batch.complete || lacks_strings {
                record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
            }
            if let Some(stage) = self.job.stage {
                let partials = partials.filter(|_| self.layout.partials);
                let by_granule = self.layout.by_granule || self.layout.partials;
                let range = PreaggRange {
                    first: batch.start,
                    ngranules: if by_granule { count } else { 1 },
                    granule_rows: self.granule_rows,
                    flags: record.link.flags | if partials.is_some() { SIFT_DERIVED_PART_PARTIALS } else { 0 },
                    rows,
                    ..PreaggRange::default()
                };
                let section = partials.or_else(|| made.summary.and_then(|summary| summary.bytes()));
                if stage.stage(section.unwrap_or_default(), range)? {
                    return Ok(());
                }
                self.roll_up(made, count, rows);
            }
            let (cube_elems, member_rows) = match &batch.stream {
                Some(stream) => (Some(stream.cube_elems()), stream.member_rows()),
                None if batch.cubes.is_null() => (None, rows),
                None => (Some(&(*batch.cubes).cube_elems), (*batch.cubes).member_rows),
            };
            let digests = batch.digests.as_deref().map(|digests| &digests[..count as usize]);
            self.source.write(&CubeSections { digests, cube_elems, member_rows, ..*made }, record, count, rows, build)
        }
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Counts granules whose stored summary is kept.
    #[cfg_attr(not(feature = "testing"), expect(unused_variables))]
    pub(super) count_reused(granules: u32) => {
#[cfg(feature = "testing")]
    // SAFETY: a counter of this backend.
    {
        sift_preagg_refresh_stats.summary_granules_reused += i64::from(granules);
    }
    };
}
