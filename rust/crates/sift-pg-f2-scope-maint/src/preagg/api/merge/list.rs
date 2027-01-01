//! Merges the lists of stored summaries that were made with lookup tables, and reads the granules that changed.
use super::PreaggMergeJob;
use super::inputs::{MergeInputs, same_lookup};
use super::lookups::LookupCheck;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD};
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_LOOKUP_REFS,
    SIFT_DERIVED_PART_PARTIALS, bms_is_member, f2c_phase_visit,
};
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::pdl::derived_run::sift_derived_predicate_begin;
use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
use crate::host::{
    sift_derived_list_abort, sift_derived_list_begin_on_view, sift_derived_list_copy_granule_remap,
    sift_derived_list_finish, sift_derived_list_matches_plan, sift_derived_list_set_deps_out, sift_part_view_section,
};
use crate::preagg::api::abi::{CPreaggIndexSpec, CPreaggPartInput};
use crate::preagg::api::build_read::{ReadColumns, sift_preagg_add_granule};
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedRecord};
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::read_api::{sift_derived_list_matches_view, sift_derived_list_open};
use crate::preagg::part::derived_list_link_flags;
use crate::preagg::payload::{Payload, PayloadSection, open_payload};
use crate::shared::{CPreaggPart, CSecInput, CSiftCompactLineageGran, SiftDerivedListBuild};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_f2_preagg::merge_runs_exec::LookupState;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;

const PHASES_FINISH: [u32; 2] = [60, 61];
const PHASE_OPEN: u32 = 62;
const MERGE_LIST_PHASE: u32 = 63;

/// A stored payload with granules of one source.
struct StoredList<'a> {
    record: SiftDerivedRecord,
    source: u32,
    /// Where the granules of the source start among those of all sources.
    first_slot: u32,
    part: *const CSiftPart,
    list: &'a SiftDerivedListPart,
}

impl StoredList<'_> {
    fn has_base_dicts(&self) -> bool {
        self.record.link.flags & SIFT_DERIVED_BASE_DICT_REF != 0
    }

    const fn cubes(&self) -> *const CPreaggPart {
        self.list.preagg.cast_const().cast()
    }
}

/// Where the summaries of a granule are stored.
#[derive(Clone, Copy)]
struct ListPlace {
    stored: usize,
    slot: u32,
    recompute_routes: bool,
}

struct ListMerge<'j, 'a> {
    job: &'j PreaggMergeJob<'a>,
    stored: Vec<StoredList<'j>>,
    /// For each granule of the part, where it is, or `None` if it has to be read.
    places: Vec<Option<ListPlace>>,
}

/// Appends one record with the summaries of all granules. Returns `false`, with nothing appended, if that is not
/// possible.
///
/// # Safety
/// The relations of the job are open, and `build` is a refresh of its index.
pub(super) unsafe fn merge_lists<'a, 'b: 'a>(
    job: &PreaggMergeJob<'a>,
    build: &mut SiftDerivedBuild<'b>,
) -> Result<bool, SiftError> {
    f2c_phase_visit(MERGE_LIST_PHASE as c_int);
    let Some(granules) = job.granule_map()? else {
        return Ok(false);
    };
    let context = PgMemCtx::growing(job.cx, c"sift merge lists")?;
    let cx = context.mcxt();
    // SAFETY: the caller upholds the same contract. The lists live in the context.
    let merged = cx.switch(|| unsafe {
        match ListMerge::open(job, granules, build)? {
            Some(merge) => merge.write(cx, build),
            None => Ok(None),
        }
    })?;
    let Some(record) = merged else {
        return Ok(false);
    };
    build.append(&record, false)?;
    build.count_copied_rows(record.part.nrows);
    Ok(true)
}

impl<'j, 'a> ListMerge<'j, 'a> {
    /// Finds the stored payload of each granule, in the current context.
    unsafe fn open(
        job: &'j PreaggMergeJob<'a>,
        granules: &[CSiftCompactLineageGran],
        build: &SiftDerivedBuild<'a>,
    ) -> Result<Option<Self>, SiftError> {
        f2c_phase_visit(PHASE_OPEN as c_int);
        // SAFETY: the caller upholds the same contract.
        let Some(mut lookups) = LookupCheck::open(job, build.lookup_view)? else {
            return Ok(None);
        };
        let mut merge = Self { job, stored: Vec::new(), places: Vec::with_capacity(granules.len()) };
        for origin in granules {
            if origin.flags & SIFT_CLNG_GRAN_EXACT == 0 {
                merge.places.push(None);
                continue;
            }
            // SAFETY: as above.
            let state = unsafe { merge.find(origin, build)?.then(|| merge.state(origin, &mut lookups)).transpose()? };
            let stored = merge.stored.len().saturating_sub(1);
            let place = |recompute_routes| {
                let slot = merge.stored[stored].record.payload_range().slot(origin.src_granule);
                Some(ListPlace { stored, slot, recompute_routes })
            };
            let place = match state {
                None | Some(LookupState::Unusable) => return Ok(None),
                Some(LookupState::Changed) => None,
                Some(LookupState::Current) => place(false),
                Some(LookupState::RouteOnly) => place(true),
            };
            merge.places.push(place);
        }
        Ok(merge.places.iter().any(Option::is_some).then_some(merge))
    }

    /// Makes the payload of a granule the last of `stored`. Returns `false` if it cannot be merged.
    unsafe fn find(
        &mut self,
        origin: &CSiftCompactLineageGran,
        build: &SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        const UNUSABLE: u32 = SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_GRANULE_PAYLOAD;
        let (source, granule) = (origin.src_idx, origin.src_granule);
        let has = |record: &SiftDerivedRecord| record.payload_range().contains(granule);
        if self.stored.last().is_some_and(|last| last.source == source && has(&last.record)) {
            return Ok(true);
        }
        let (index, src_gen) = (self.job.cubes.index, self.job.lineage.sources[source as usize].src_gen);
        let record = self.job.previous.find_granule(src_gen, granule)?.map(|(_, record)| record);
        let Some(record) = record.filter(|record| has(record) && record.link.flags & UNUSABLE == 0) else {
            return Ok(false);
        };
        // SAFETY: the record is one of the index, and the view is that of the refresh.
        let (part, list) = unsafe {
            let part = open_payload(index, &record.part)?;
            let view = build.lookup_view.map(|v| v.handle).as_ptr();
            let list = guard(|| {
                sift_derived_list_open(index.as_ptr(), part)
                    .as_ref()
                    .filter(|list| !list.preagg.is_null() && sift_derived_list_matches_view(*list, view))
            })?;
            (part, list)
        };
        let Some(list) = list else {
            return Ok(false);
        };
        let stored = StoredList { record, source, first_slot: self.job.lineage.first_slot(source), part, list };
        let range = record.payload_range();
        // SAFETY: an open list has its summaries.
        let has_all = range.physical_start + range.len <= unsafe { (*stored.cubes()).hdr.ngranules };
        let is_alike = self
            .stored
            .first()
            .is_none_or(|first| same_lookup(first.list, list) && first.has_base_dicts() == stored.has_base_dicts());
        self.stored.push(stored);
        Ok(has_all && is_alike)
    }

    /// Whether the granule, which is in the last payload, agrees with its rows and with the lookup tables of today.
    unsafe fn state(
        &self,
        origin: &CSiftCompactLineageGran,
        lookups: &mut LookupCheck<'_>,
    ) -> Result<LookupState, SiftError> {
        let StoredList { record, first_slot, .. } = &self.stored[self.stored.len() - 1];
        let (source, granule) = (&self.job.lineage.sources[origin.src_idx as usize], origin.src_granule);
        let dv_miss = record.link.src_dv_gen != source.dv_gen || record.link.src_ndead != source.ndead;
        // SAFETY: the record is one of the index.
        unsafe {
            if !self.job.folded.clean(record, source, origin.flags, *first_slot, granule, dv_miss)? {
                return Ok(LookupState::Changed);
            }
            lookups.state(record, record.payload_range().slot(granule))
        }
    }

    /// Writes the lists as one. Returns `None` if they cannot be merged.
    ///
    /// # Safety
    /// As for [`merge_lists`], and `cx` is current.
    unsafe fn write(
        &self,
        cx: McxtRef<'_>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<Option<SiftDerivedRecord>, SiftError> {
        let (job, spec, base) = (self.job, self.job.cubes.spec, self.job.cubes.base);
        let (index, part, desc) = (job.cubes.index, ptr::from_ref(job.part), job.cubes.part);
        let ngranules = desc.ngranules;
        // SAFETY: the caller upholds the same contract.
        let (remap, matches_plan) = guard(|| unsafe {
            let remap = (*(*base.store).host).build_col_remap.map_or(ptr::null(), |remap| {
                remap(base.store.cast_const().cast(), base.rel.cast(), part.cast(), cx.as_ptr().cast())
            });
            let matches =
                |stored: &StoredList<'_>| sift_derived_list_matches_plan(stored.list, &spec.plan, spec.plan.ncols);
            (remap, self.stored.iter().all(matches))
        })?;
        if !remap.is_null() || !matches_plan || !spec.image_leaves.is_null() {
            return Ok(None);
        }
        let parts = &*cx.alloc_slice(&self.stored.iter().map(|stored| stored.part).collect::<Vec<_>>())?;
        // SAFETY: as above.
        let mut inputs = unsafe { MergeInputs::of_open(cx, index, spec, parts)? };
        let has_dicts = !spec.dict_leaves.is_null();
        let base_dicts = has_dicts && self.stored[0].has_base_dicts();
        if has_dicts && !(base_dicts && inputs.take_base_dicts(job, |at| self.stored[at].source)?) {
            return Ok(None);
        }
        let has_codes_to_map = |(at, stored): (usize, &StoredList<'_>)| {
            // SAFETY: an open list has its summaries.
            inputs.maps_of(at).iter().any(|codes| !codes.is_null())
                && unsafe { has_dict_distinct(stored.cubes(), spec) }
        };
        if self.stored.iter().enumerate().any(has_codes_to_map) {
            return Ok(None);
        }
        // SAFETY: as above.
        unsafe {
            let sections = self.sections(cx)?;
            let list = guard(|| {
                let (source, view) = (&spec.lookup, build.lookup_view);
                sift_derived_list_begin_on_view(source, &spec.plan, ngranules, view, true, false, build.budget)
            })?;
            let list = ptr::from_mut(list);
            if !self.add_granules(cx, list, &inputs, sections, build)? {
                guard(|| sift_derived_list_abort(list.as_mut()))?;
                return Ok(None);
            }
            let Some((list, deps, link_flags)) = finish_list(list, ngranules)? else {
                return Ok(None);
            };
            let mut record = SiftDerivedRecord::default();
            (record.link.src_gen, record.part.level) = (desc.part_gen, desc.level);
            record.link.flags = SIFT_DERIVED_BATCH_DV
                | SIFT_DERIVED_PART_PARTIALS
                | link_flags
                | if base_dicts { SIFT_DERIVED_BASE_DICT_REF } else { 0 };
            let mut payload = Payload::new(list);
            if let Some(deps) = deps {
                payload.push(deps);
            }
            payload.write(index, job.shape(desc.nrows, ngranules), &mut record, &mut build.guard)?;
            if let Some(deps) = deps {
                deps.close()?;
            }
            Ok(Some(record))
        }
    }

    /// The bytes that the summaries of each payload point into.
    unsafe fn sections<'c>(&self, cx: McxtRef<'c>) -> Result<&'c [*const c_char], SiftError> {
        let sections = cx.alloc_zeroed_slice::<*const c_char>(self.stored.len())?;
        for (section, stored) in sections.iter_mut().zip(&self.stored) {
            let (index, part) = (self.job.cubes.index.as_ptr(), stored.part);
            // SAFETY: the caller upholds the same contract.
            *section = guard(|| unsafe {
                let list = sift_part_view_section(&*index, &*part, SiftSectionTag::SecDerivedList as u16)
                    .as_ptr()
                    .cast::<c_char>();
                list.add((*stored.cubes()).sec_base as usize)
            })?;
        }
        Ok(sections)
    }

    /// Copies the stored granules to the new list, and reads the others.
    unsafe fn add_granules(
        &self,
        cx: McxtRef<'_>,
        list: *mut SiftDerivedListBuild,
        inputs: &MergeInputs<'_>,
        sections: &[*const c_char],
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        let (job, descs) = (self.job, self.job.granules()?);
        // SAFETY: the caller upholds the same contract.
        unsafe {
            let mut reader = None;
            if self.places.iter().any(Option::is_none) {
                reader = Some(ListGranuleReader::open(job, cx)?);
            }
            for (g, (place, desc)) in (0_u32..).zip(self.places.iter().zip(descs)) {
                guard(sift_host_preagg_check_interrupts)?;
                let added = match (place, &mut reader) {
                    (Some(place), _) => guard(|| {
                        let (stored, section) = (self.stored[place.stored].list, sections[place.stored]);
                        let maps = inputs.maps_of(place.stored);
                        let code = |leaf: usize, key: usize| (!maps[leaf].is_null()).then(|| *maps[leaf].add(key));
                        let len = (*self.stored[place.stored].cubes()).sec_len as usize;
                        let bytes = sift_pg_base::guard::opt_slice(section.cast(), len);
                        sift_derived_list_copy_granule_remap(
                            &mut *list,
                            stored,
                            bytes,
                            place.slot,
                            g,
                            &*ptr::from_ref(desc).cast(),
                            code,
                            place.recompute_routes,
                        )
                    })?,
                    (None, Some(reader)) => reader.add(list, g, desc, inputs, build)?,
                    (None, None) => false,
                };
                if !added {
                    return Ok(false);
                }
            }
            if let Some(reader) = reader {
                guard(|| sift_derived_predicate_end(reader.input.predicate.cast_mut().cast()))?;
            }
        }
        Ok(true)
    }
}

/// Reads granules of the merged part.
struct ListGranuleReader<'c> {
    input: CPreaggPartInput,
    spec: &'c CPreaggIndexSpec,
    columns: ReadColumns,
    scratch: PgMemCtx<'c>,
}

impl<'c> ListGranuleReader<'c> {
    unsafe fn open<'a: 'c>(job: &PreaggMergeJob<'a>, cx: McxtRef<'c>) -> Result<Self, SiftError> {
        let (heap, spec) = (job.cubes.heap, job.cubes.spec);
        // SAFETY: the caller has the relations open.
        let predicate = guard(|| unsafe { sift_derived_predicate_begin(heap, spec.predicate) })?;
        let input = CPreaggPartInput {
            base: job.cubes.base,
            part: job.part,
            remap: ptr::null_mut(),
            predicate: cx.alloc(predicate)?,
            dv: ptr::null(),
            cd_map: ptr::null_mut(),
            local_dicts: ptr::null_mut(),
        };
        // SAFETY: as above.
        let columns = guard(|| unsafe { ReadColumns::new(&input, spec) })?;
        Ok(Self { input, spec, columns, scratch: PgMemCtx::growing(cx, c"sift merge lookup granule")? })
    }

    unsafe fn add(
        &mut self,
        list: *mut SiftDerivedListBuild,
        g: u32,
        desc: &CSiftGranuleDesc,
        inputs: &MergeInputs<'_>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        let Self { input, spec, columns, scratch } = self;
        let dicts = inputs.dicts().as_ptr().cast();
        // SAFETY: the caller upholds the same contract.
        let added = scratch.mcxt().switch(|| {
            guard(|| unsafe {
                let cubes = ptr::null_mut();
                sift_preagg_add_granule(cubes, None, list, g, g, desc, input, spec, columns, dicts, None)
            })
        })??;
        scratch.reset()?;
        let rows = u64::from(desc.nrows);
        build.granules_read += 1;
        build.base_rows_rescanned += rows;
        build.scanned_bytes += u64::from(desc.data_len);
        #[cfg(feature = "testing")]
        // SAFETY: a counter of this backend.
        unsafe {
            crate::preagg::sift_preagg_refresh_stats.base_rows_rescanned += rows as i64;
        }
        Ok(added)
    }
}

type FinishedList<'s> = (PayloadSection<'s>, Option<PayloadSection<'s>>, u32);

/// The sections of a complete list, and what its record says about them.
unsafe fn finish_list<'s>(
    list: *mut SiftDerivedListBuild,
    ngranules: u32,
) -> Result<Option<FinishedList<'s>>, SiftError> {
    let (mut deps, mut has_refs, mut len) = (CSecInput::default(), false, 0);
    PHASES_FINISH.into_iter().for_each(|p| f2c_phase_visit(p as c_int));
    // SAFETY: the caller passes a complete list.
    unsafe {
        let bytes = guard(|| {
            sift_derived_list_set_deps_out(list.as_mut(), &mut deps, None, &mut has_refs);
            sift_derived_list_finish(list, ngranules, ptr::null(), &mut len).cast_const().cast::<u8>()
        })?;
        let deps = PayloadSection::from_input(deps);
        if bytes.is_null() {
            if let Some(deps) = deps {
                deps.close()?;
            }
            return Ok(None);
        }
        let flags = derived_list_link_flags(bytes.cast()) | if has_refs { SIFT_DERIVED_LOOKUP_REFS } else { 0 };
        let list = PayloadSection::new(SiftSectionTag::SecDerivedList, opt_slice(bytes, len as usize));
        Ok(Some((list, deps, flags)))
    }
}

/// Whether some summaries count different values of a column that is stored as codes.
unsafe fn has_dict_distinct(cubes: *const CPreaggPart, spec: &CPreaggIndexSpec) -> bool {
    // SAFETY: the caller has the summaries open, and the set belongs to the spec.
    unsafe {
        let cubes = &*cubes;
        cubes.cube[..usize::from(cubes.hdr.ncubes)].iter().any(|cube| {
            let leaves = &cube.dist_leaf[..usize::from(cube.ndistinct)];
            leaves.iter().any(|&leaf| bms_is_member(c_int::from(leaf), spec.dict_leaves.cast()))
        })
    }
}
