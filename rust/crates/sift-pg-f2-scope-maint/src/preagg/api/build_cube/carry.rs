//! Finds the stored summaries that still hold, and links their payloads once more.
use super::super::abi::{CPart, certify_list_header};
use super::super::am::sift_preagg_packed_dv;
use super::super::build_read::sift_preagg_dv_diff_excluded;
use super::super::cd_stamp::{SourceDeltas, StoredImages, cd_equal, dicts_match, images_cover, read_stamps, stamp_at};
use super::super::engine_v2::{sift_preagg_part_open, sift_preagg_part_open_section};
use super::{CubeBuilder, count_reused};
use crate::f2::consts::{F2C_PV_RANGE_CLEAN_IN_PLAN, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_PARTIALS,
    f2c_phase_visit,
};
use crate::f2::preagg::pdl::preagg::sift_derived_list_stamps_current;
use crate::host::{sift_derived_list_matches_plan, sift_part_section, sift_part_view_section};
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::dict::part_dictionary;
use crate::preagg::distinct::SiftDictEnc;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::rdep::sift_derived_list_stale_slots;
use crate::preagg::lookup::read_api::sift_derived_list_open;
use crate::preagg::payload::open_payload;
#[cfg(feature = "testing")]
use crate::preagg::sift_preagg_refresh_stats;
use crate::shared::CPreaggPart;
use core::cell::Cell;
use core::ffi::c_char;
use core::ops::Range;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_preagg::cd_stamp::CdDigest;
use sift_f2_preagg::merge_plan::{
    LinkedPayload, Repack, compute_carried_slice_flags, payloads_to_repack, range_clean_in_plan,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::externs::sift_format_write_ceiling;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::storage::abi::Deletes;
use sift_pg_f2_storage::storage::part::granule_state::GranuleStates;

/// The bit of a record that says that its lookup stamps were checked again.
const LOOKUP_CERTIFIED: u32 = 1 << 9;

/// The stored payload that the last granule was in.
#[derive(Default)]
pub(super) struct Prior<'a> {
    pub record: Option<SiftDerivedRecord>,
    /// `None` if the payload cannot be read with the dictionaries of today.
    pub cubes: Option<PriorCubes<'a>>,
}

pub(super) struct PriorCubes<'a> {
    pub cubes: *const CPreaggPart,
    pub section: *const c_char,
    pub lookup: *const SiftDerivedListPart,
    pub lookup_current: bool,
    /// A bit for each granule whose lookups changed. Null means all of them.
    lookup_stale: *const u8,
    /// The dictionaries of the payload, if its codes have to be mapped.
    pub dicts: Option<&'a [*const SiftDictEnc]>,
    deletes: Option<Deletes<'a>>,
    stamps: Option<GranuleStates<'a>>,
    ngranules: u32,
    /// The deletes are stored with the payload, and are numbered like its granules.
    own_deletes: bool,
    can_carry: bool,
}

impl PriorCubes<'_> {
    crate::scope::store::pg::pg_safe_methods! {
            /// # Safety
            /// The payload has the granule `slot`.
            is_stale(&self, slot: u32) -> bool => {
    if self.lookup.is_null() || self.lookup_current {
                return false;
            }
            // SAFETY: the map has a bit for each granule of the payload.
            self.lookup_stale.is_null() || { *self.lookup_stale.add(slot as usize / 8) } & 1 << (slot % 8) != 0
            };
        }
}

pub(super) enum Carried {
    /// Records that still hold cover the granules up to this one.
    Until(u32),
    /// The granules up to this one are made again.
    Not(u32),
}

impl<'a> CubeBuilder<'a> {
    pub(super) fn links_granules(&self) -> bool {
        self.previous.is_some_and(|ledger| ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
    }

    /// The stored record that a granule is in.
    pub(super) fn stored_record(&self, granule: u32) -> Result<Option<SiftDerivedRecord>, SiftError> {
        if let Some(record) = self.prior.record.filter(|record| record.payload_range().contains(granule)) {
            return Ok(Some(record));
        }
        let Some(ledger) = self.previous else {
            return Ok(None);
        };
        Ok(ledger.find_granule(self.job.part.part_gen, granule)?.map(|(_, record)| record))
    }

    crate::scope::store::pg::pg_safe_methods! {
            /// Links the stored payload at `start` once more, as far as its granules did not change.
            pub(super) carry(&mut self, start: u32, build: &mut SiftDerivedBuild<'_>) -> Result<Carried, SiftError> => {
    let (spec, end) = (self.job.spec, self.job.end);
            let linked = self.layout.by_granule || (self.layout.partials && self.links_granules());
            if self.job.stage.is_some() || self.old.is_none() || !linked {
                return Ok(Carried::Not(end));
            }
            let record = self.stored_record(start)?;
            let Some(record) = record.filter(|record| record.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD == 0) else {
                return Ok(Carried::Not(end));
            };
            let range = record.payload_range();
            if range.payload_id == 0 {
                return Ok(Carried::Not(end));
            }
            let (record_end, reach) = (range.end(), end.min(range.end()));
            let whole = start == range.logical_start && reach == record_end;
            let scattered = self.repack.as_ref().is_some_and(|repack| repack.contains(range.payload_id));
            if !scattered
                && whole
                && spec.lookup.decl.is_null()
                && record.link.flags & SIFT_DERIVED_BATCH_DV != 0
                && planned_clean(&build.plan_dirty, start..record_end)
            {
                return self.link(&record, start..record_end, false, build);
            }
            if !range.contains(start) {
                return Ok(Carried::Not(end));
            }
            if scattered {
                return Ok(Carried::Not(self.rebuild_stop(reach)?));
            }
            // SAFETY: the caller upholds the same contract.
            {
                self.open_prior(Some(record), false, build)?;
                let Some(prior) = self.prior.cubes.as_ref().filter(|prior| prior.can_carry) else {
                    return Ok(Carried::Not(self.rebuild_stop(reach)?));
                };
                let certify = !prior.lookup.is_null() && !prior.lookup_current;
                let can_slice = sift_format_write_ceiling >= i32::from(SIFT_F2_FMT_2_4)
                    && prior.own_deletes
                    && prior.ngranules <= u32::from(u16::MAX);
                let mut clean_end = start;
                for g in start..reach {
                    if !self.is_clean(prior, &record, g)? {
                        break;
                    }
                    clean_end = g + 1;
                }
                if (whole && clean_end == reach) || (can_slice && clean_end > start) {
                    return self.link(&record, start..clean_end, certify, build);
                }
                let mut dirty_end = start + 1;
                while can_slice && dirty_end < reach && !self.is_clean(prior, &record, dirty_end)? {
                    dirty_end += 1;
                }
                Ok(Carried::Not(if can_slice && dirty_end < reach { dirty_end } else { self.rebuild_stop(reach)? }))
            }
            };
        }

    /// Appends a stored record for `granules`, all or some of those that it has.
    fn link(
        &self,
        stored: &SiftDerivedRecord,
        granules: Range<u32>,
        certify: bool,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<Carried, SiftError> {
        let (mut kept, span) = (*stored, granules.len() as u32);
        kept.link.flags =
            compute_carried_slice_flags(self.job.record.link.flags, kept.link.flags, kept.link.src_dv_gen);
        if certify && let Some(view) = build.lookup_view {
            kept.lookup_stamp = view.stamps();
            kept.link.flags |= LOOKUP_CERTIFIED;
        }
        if granules.start != stored.granule || span != stored.granule_span() {
            let of_run = &self.source.granules[granules.start as usize..granules.end as usize];
            kept.part.nrows = of_run.iter().map(|granule| u64::from(granule.nrows)).sum();
            let _ = kept.cut(granules.start, span, false);
        }
        build.append(&kept, true)?;
        count_reused(span);
        build.count_carried_rows(kept.part.nrows);
        build.reused_batches += 1;
        Ok(Carried::Until(granules.end))
    }

    /// Where granules that are made again up to `stop` end, once the scattered payloads that follow go with them.
    fn rebuild_stop(&self, mut stop: u32) -> Result<u32, SiftError> {
        let (end, part_gen) = (self.job.end, self.job.part.part_gen);
        let (Some(repack), Some(ledger)) = (&self.repack, self.previous) else {
            return Ok(stop);
        };
        if matches!(repack, Repack::All) {
            return Ok(end);
        }
        loop {
            if stop >= end {
                break;
            }
            let next = ledger.find_granule(part_gen, stop)?.map(|(_, record)| record);
            let Some(next) = next.filter(|next| next.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD == 0) else {
                stop += 1;
                continue;
            };
            let range = next.payload_range();
            if range.payload_id != 0 && !repack.contains(range.payload_id) {
                break;
            }
            stop = end.min(range.end());
        }
        Ok(stop)
    }

    pub(super) fn digest(&self, granule: u32) -> CdDigest {
        let (map, spec, base) = (self.source.input.cd_map.cast_const(), self.job.spec, self.job.base);
        // SAFETY: the caller upholds the same contract.
        SourceDeltas { map, spec, base }.digest(granule)
    }

    /// Whether a stored summary was made of the rows that the granule has now.
    pub(super) fn has_same_rows(
        &self,
        prior: &PriorCubes<'_>,
        record: &SiftDerivedRecord,
        granule: u32,
        digest: CdDigest,
    ) -> Result<bool, SiftError> {
        let (input, slot) = (self.source.input, record.payload_range().slot(granule));
        let (wanted, stored) = self.columns.of_predicate();
        let deletes_slot = if prior.own_deletes { slot } else { granule };
        // SAFETY: the caller upholds the same contract, and the payload has the granule.
        unsafe {
            let current = input.dv.as_ref().map(|dv| Deletes::from_ref(dv));
            Ok(cd_equal(stamp_at(prior.stamps, slot), digest)
                && (Deletes::granules_equal(prior.deletes, deletes_slot, current, granule)
                    || sift_preagg_dv_diff_excluded(
                        input,
                        &self.source.granules[granule as usize],
                        granule,
                        prior.deletes.map_or(ptr::null(), |dv| core::ptr::from_ref(dv.as_raw())).cast(),
                        deletes_slot,
                        input.dv.cast(),
                        wanted,
                        stored,
                        sift_pg_base::pg::context(self.granule_cx.mcxt().as_ptr()),
                    )?))
        }
    }

    /// Whether the stored record of a granule can be linked as it is.
    fn is_clean(&self, prior: &PriorCubes<'_>, record: &SiftDerivedRecord, granule: u32) -> Result<bool, SiftError> {
        if !prior.own_deletes && prior.deletes.is_some_and(|d| d.dead_count(granule) > 0) {
            return Ok(false);
        }
        // SAFETY: the caller upholds the same contract.
        {
            Ok(!prior.is_stale(record.payload_range().slot(granule))
                && self.has_same_rows(prior, record, granule, self.digest(granule))?)
        }
    }

    /// Opens the payload of `record`, unless it is open. `remap` asks for its dictionaries too.
    pub(super) fn open_prior(
        &mut self,
        record: Option<SiftDerivedRecord>,
        remap: bool,
        build: &SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let Some(record) = record else {
            self.prior = Prior::default();
            return Ok(());
        };
        let maps_codes =
            remap && !self.source.input.local_dicts.is_null() && record.link.flags & SIFT_DERIVED_BASE_DICT_REF == 0;
        let is_open = self.prior.record.is_some_and(|open| open.shares_payload(&record))
            && self.prior.cubes.as_ref().is_none_or(|cubes| !maps_codes || cubes.dicts.is_some());
        if !is_open {
            self.prior = Prior::default();
            self.prior_cx.reset()?;
            // SAFETY: the caller upholds the same contract. What is opened is dropped before its context.
            let cubes = self.prior_cx.mcxt().switch(|| self.open_cubes(&record, maps_codes, build))?;
            self.prior.cubes = cubes;
        }
        self.prior.record = Some(record);
        Ok(())
    }

    /// Opens the summaries of a stored record in the current context.
    fn open_cubes(
        &self,
        record: &SiftDerivedRecord,
        maps_codes: bool,
        build: &SiftDerivedBuild<'_>,
    ) -> Result<Option<PriorCubes<'a>>, SiftError> {
        let (index, spec, flags) = (self.job.index.as_ptr(), self.job.spec, record.link.flags);
        if record.link.derived_gen == 0 || flags & SIFT_DERIVED_GRANULE_PAYLOAD != 0 {
            return Ok(None);
        }
        // SAFETY: the caller upholds the same contract. The record is one of the index.
        unsafe {
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.prior_payload_opens += 1;
            }
            let part = open_payload(self.job.index, &record.part)?;
            let local = self.source.input.local_dicts.cast_const();
            let columns = opt_slice(self.source.dicts, spec.plan.ncols.max(0) as usize);
            if !dicts_match(index, record, part, spec, local, columns)? {
                return Ok(None);
            }
            let mut dicts = None;
            if maps_codes {
                let cx = McxtRef::from_raw(ptr::null_mut());
                let stored = cx.alloc_zeroed_slice(spec.plan.ncols as usize)?;
                if !load_dicts(&*index, &*part, local.as_ref(), Cell::from_mut(&mut *stored).as_slice_of_cells())? {
                    return Ok(None);
                }
                dicts = Some(&*stored);
            }
            let own_deletes = flags & SIFT_DERIVED_BATCH_DV != 0;
            let mut prior = PriorCubes {
                cubes: ptr::null(),
                section: ptr::null(),
                lookup: ptr::null(),
                lookup_current: false,
                lookup_stale: ptr::null(),
                dicts,
                deletes: self.stored_deletes(record, &*part),
                stamps: None,
                ngranules: (*part.cast::<CPart>()).hdr().ngranules,
                own_deletes,
                can_carry: own_deletes || sift_part_section(part, SiftSectionTag::SecDelvec as u16).is_null(),
            };
            prior.cubes = if self.layout.has_lookup {
                if !self.open_lookup(record, &*part, build, &mut prior) {
                    return Ok(None);
                }
                (*prior.lookup).preagg.cast()
            } else if !self.layout.by_granule && flags & SIFT_DERIVED_PART_PARTIALS != 0 {
                sift_preagg_part_open_section(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    part.cast_mut(),
                    SiftSectionTag::SecPreaggRollup as u16,
                )
            } else if self.layout.by_granule || own_deletes {
                sift_preagg_part_open(index, part.cast_mut())
            } else {
                ptr::null_mut()
            };
            let Some(cubes) = prior.cubes.as_ref() else {
                return Ok(None);
            };
            prior.stamps = GranuleStates::from_section(sift_pg_base::pg::borrow::PgRef::from_raw(
                read_stamps(&*index, record, &*part)?.cast(),
            ));
            let section = sift_part_view_section(sift_pg_base::pg::held(index), &*part, cubes.sec_tag);
            prior.section = section.as_ptr().cast::<c_char>().add(cubes.sec_base as usize);
            Ok(Some(prior))
        }
    }

    /// The deletes that the payload of a record was made without.
    fn stored_deletes(
        &self,
        record: &SiftDerivedRecord,
        part: &sift_pg_col::host::types::CSiftPart,
    ) -> Option<Deletes<'a>> {
        if record.link.flags & SIFT_DERIVED_BATCH_DV == 0 {
            return self.old_deletes;
        }
        let granules = &self.source.granules[(record.granule - record.slice_offset()) as usize..];
        unsafe {
            let (index, hdr) = (self.job.index.as_ptr(), (*ptr::from_ref(part).cast::<CPart>()).hdr());
            let raw: *const sift_pg_f2_storage::storage::l0::delvec::CDv =
                sift_preagg_packed_dv(index, record, part, hdr.ngranules, hdr.nrows, granules.as_ptr())
                    .cast_const()
                    .cast();
            raw.as_ref().map(|dv| Deletes::from_ref(dv))
        }
    }

    /// Opens the list of a stored payload with a lookup, and finds what changed in the tables that it was made with.
    fn open_lookup(
        &self,
        record: &SiftDerivedRecord,
        part: &sift_pg_col::host::types::CSiftPart,
        build: &SiftDerivedBuild<'_>,
        prior: &mut PriorCubes<'_>,
    ) -> bool {
        let (spec, Some(view), Some(previous)) = (self.job.spec, build.lookup_view, build.previous) else {
            return false;
        };
        let verdict = previous.verdict;
        unsafe {
            let list = sift_derived_list_open(self.job.index.as_ptr(), ptr::from_ref(part).cast_mut());
            if list.is_null() || !sift_derived_list_matches_plan(&*list, &spec.plan, spec.plan.ncols) {
                return false;
            }
            certify_list_header(&mut (*list).hdr, Some(previous), record);
            prior.lookup = list;
            prior.lookup_current = sift_derived_list_stamps_current(verdict.cast(), list, view.snapshot().as_ptr());
            if !prior.lookup_current {
                let source = ptr::from_ref(&spec.lookup).cast();
                prior.lookup_stale = sift_derived_list_stale_slots(
                    source,
                    spec.plan.ncols,
                    view.handle.as_ptr().as_mut(),
                    &*list,
                    verdict.cast(),
                );
            }
        }
        true
    }

    /// Takes the images of the dictionaries from the payload at `start`, if they hold every string up to a granule,
    /// which it returns.
    pub(super) fn reuse_images(&self, start: u32, stop: u32) -> Result<Option<u32>, SiftError> {
        let other = SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_HAS_WHERE_EXC;
        let stored = if self.old.is_some() { self.stored_record(start)? } else { None };
        let stored = stored.filter(|stored| stored.granule <= start && stored.link.derived_gen != 0);
        let Some(record) = stored.filter(|stored| stored.link.flags & other == 0) else {
            return Ok(None);
        };
        let covered = stop.min(record.granule + record.granule_span());
        if self.repack.is_some() && covered != stop {
            return Ok(None);
        }
        let (index, input) = (self.job.index.as_ptr(), self.source.input);
        let own_deletes = record.link.flags & SIFT_DERIVED_BATCH_DV != 0;
        // SAFETY: the caller upholds the same contract.
        unsafe {
            let part = open_payload(self.job.index, &record.part)?;
            let first = if own_deletes { record.granule - record.slice_offset() } else { 0 };
            let images = StoredImages { record: &record, part, deletes: self.stored_deletes(&record, &*part), first };
            let covers = images_cover(
                &*index,
                images,
                input,
                self.job.spec,
                <*const sift_abi::PgBitmapset>::as_ref((*input.predicate).attrs),
                start..covered,
            )?;
            Ok((covers && load_dicts(sift_pg_base::pg::held(index), &*part, input.local_dicts.as_ref(), self.dicts)?)
                .then_some(covered))
        }
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Loads the dictionaries of `leaves` from a stored payload. Returns `false` if it lacks one.
    load_dicts(index: &HostRel, part: &sift_pg_col::host::types::CSiftPart, leaves: Option<&sift_abi::PgBitmapset>, dicts: &[Cell<*const SiftDictEnc>],) -> Result<bool, SiftError> => {
// SAFETY: the caller has the part open.
    for leaf in { bms_iter(leaves.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()).cast()) } {
        // SAFETY: as above.
        let dict = part_dictionary(index, part, leaf)?;
        dicts[leaf as usize].set(dict);
        if dict.is_null() {
            return Ok(false);
        }
    }
    Ok(true)
    };
}

/// The payloads of a source part that hold too little that is still in use, or are too many.
pub(super) fn scattered_payloads(ledger: &SiftDerivedLedger, part_gen: u64) -> Result<Option<Repack>, SiftError> {
    let mut at = ledger.lower(part_gen)?;
    let mut payloads = Vec::new();
    while let Some(record) = ledger.next_of(part_gen, &mut at)? {
        let range = record.payload_range();
        payloads.push(LinkedPayload {
            derived_gen: range.payload_id,
            granules: record.part.ngranules.into(),
            live_granules: range.len.into(),
            bytes: record.part.nbytes,
        });
    }
    Ok(payloads_to_repack(payloads))
}

/// Whether the plan of the refresh found no change in `granules`.
fn planned_clean(dirty: &[u64], granules: Range<u32>) -> bool {
    f2c_phase_visit(F2C_PV_RANGE_CLEAN_IN_PLAN);
    range_clean_in_plan((!dirty.is_empty()).then_some(dirty), granules.start, granules.end)
}
