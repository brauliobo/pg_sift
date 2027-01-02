//! Compares the deleted rows of a base part with those that a derived index left out.
use super::planner::DerivedPlanInputs;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_UNSETTLED_DV, SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_DV,
    SIFT_DREBUILD_UNSETTLED_DV, bms_is_member, sift_part_granule_dir, sift_part_open_desc,
};
use crate::preagg::api::abi::{CPreaggIndexSpec, CSiftColRemap};
use crate::preagg::api::am::sift_preagg_packed_dv;
use crate::preagg::api::build_read::sift_preagg_part_dicts;
use crate::preagg::api::cd_stamp::{dicts_match, part_deletes, stale_granules};
use crate::preagg::api::row_filter::RowFilter;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::distinct::SiftDictEnc;
use core::cell::Cell;
use core::ops::Range;
use core::ptr;
use sift_abi::PgBitmapset;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::storage::abi::Deletes;
use sift_pg_f2_storage::storage::lookup::impact::mark_granules;

/// What is known of a stored payload. Several records can be about one.
struct DeletePayload<'a> {
    derived_gen: u64,
    part: *mut CSiftPart,
    dicts_match: Option<bool>,
    deletes: Option<Option<Deletes<'a>>>,
}

/// One part of the base, with what the records of an index about it are compared to.
/// What it opens is in the memory context that is current while it lives.
pub(super) struct DeleteDiff<'a> {
    inputs: &'a DerivedPlanInputs<'a>,
    spec: &'a CPreaggIndexSpec,
    previous: &'a SiftDerivedLedger,
    source: &'a SiftDerivedSourcePart,
    by_granule: bool,
    unsettled: bool,
    part: *mut CSiftPart,
    granules: &'a [CSiftGranuleDesc],
}

struct Compared<'a> {
    diff: &'a DeleteDiff<'a>,
    remap: *const CSiftColRemap,
    dicts: &'a [*const SiftDictEnc],
    /// The columns that the index encodes with dictionaries of its own.
    local: *const PgBitmapset,
    /// Whether a payload has dictionaries that must equal those of the base.
    shares_dicts: bool,
    deletes: Option<Deletes<'a>>,
    /// The deletes that all records left out, for an index that does not keep them with each payload.
    prior: Option<Deletes<'a>>,
    payloads: Vec<DeletePayload<'a>>,
    predicate: Option<RowFilter<'a>>,
}

impl<'a> DeleteDiff<'a> {
    crate::scope::store::pg::pg_safe_methods! {
            /// # Safety
            /// The relations are open, and what the records point to is valid. The current context outlives the value.
            pub(super) open(inputs: &'a DerivedPlanInputs<'a>, spec: &'a CPreaggIndexSpec, previous: &'a SiftDerivedLedger, source: &'a SiftDerivedSourcePart, by_granule: bool,) -> Result<Self, SiftError> => {
    let desc = &source.part;
            // SAFETY: the caller upholds the same contract. A part has as many directory entries as granules.
            let (part, granules) = guard(|| {
                let part = sift_part_open_desc(inputs.base.rel, desc, source.part_id);
                (part, opt_slice(sift_part_granule_dir(&*inputs.base.rel, &*part), desc.ngranules.max(1) as usize))
            })?;
            let unsettled = desc.dv_blk != INVALID_BLOCK_NUMBER && desc.flags & SIFT_PART_FLAG_DV_SETTLED as u16 == 0;
            Ok(Self { inputs, spec, previous, source, by_granule, unsettled, part, granules })
            };
        }

    /// The bytes that opening the part read.
    pub(super) const fn bytes_read(&self) -> u64 {
        size_of_val(self.granules) as u64 + BLCKSZ as u64
    }

    /// How many granules from `first` on are marked, with their rows and bytes.
    pub(super) fn sum_marked(&self, dirty: &[u64], first: u32) -> (u32, u64, u64) {
        let marked =
            (0u32..).zip(self.granules).filter(|&(g, _)| g >= first && dirty[(g / 64) as usize] >> (g % 64) & 1 != 0);
        marked.fold((0, 0, 0), |(granules, rows, bytes), (_, granule)| {
            (granules + 1, rows + u64::from(granule.nrows), bytes + u64::from(granule.data_len))
        })
    }

    /// Marks the granules whose changed columns are not those that the index was made with.
    pub(super) fn compare_deltas(&self, dirty: &mut [u64]) -> Result<bool, SiftError> {
        let DerivedPlanInputs { index, base, snapshot, .. } = *self.inputs;
        // SAFETY: `open` promises that the inputs are valid.
        stale_granules(index, base, Some(self.spec), snapshot, self.previous, self.source, Some(dirty))
    }

    /// Marks the granules whose records do not say what the part holds now, and says why.
    pub(super) fn compare(&self, dirty: &mut [u64]) -> Result<u16, SiftError> {
        let (src_gen, ng) = (self.source.part.part_gen, self.granules.len() as u32);
        let mut at = self.previous.lower(src_gen)?;
        let mut compared = Compared::open(self, at)?;
        let (mut covered, mut reasons) = (0, 0);
        while let Some(record) = self.previous.next_of(src_gen, &mut at)? {
            let granules =
                if self.by_granule { record.granule..(record.granule + record.granule_span()).min(ng) } else { 0..ng };
            if granules.start > covered {
                mark_granules(dirty, covered..granules.start);
                reasons |= SIFT_DREBUILD_DICT_OR_META;
            }
            covered = granules.end;
            reasons |= compared.record(&record, granules, dirty)?;
            if !self.by_granule {
                break;
            }
        }
        compared.close()?;
        if covered < ng {
            mark_granules(dirty, covered..ng);
            reasons |= SIFT_DREBUILD_DICT_OR_META;
        }
        Ok(reasons)
    }
}

impl<'a> Compared<'a> {
    crate::scope::store::pg::pg_safe_methods! {
            open(diff: &'a DeleteDiff<'a>, first: usize) -> Result<Self, SiftError> => {
    let DeleteDiff { inputs, spec, source, part, .. } = *diff;
            let desc = &source.part;
            // SAFETY: what is opened stays in the current context, which outlives `diff`.
            let cx = { McxtRef::from_raw(ptr::null_mut()) };
            let dicts = cx.alloc_slice(&vec![ptr::null::<SiftDictEnc>(); spec.plan.ncols.max(1) as usize])?;
            let rows: Vec<u16> = diff.granules.iter().map(|granule| granule.nrows).collect();
            // SAFETY: `DeleteDiff::open` promises that the inputs are valid, and there is an entry of `dicts` for each column.
            let (remap, local, shares_dicts, deletes) = guard(|| {
                let base = inputs.base;
                let remap: *const CSiftColRemap = match (*(*base.store).host).build_col_remap {
                    Some(remap) => remap(base.store.cast(), base.rel.cast(), part.cast(), cx.as_ptr().cast()).cast(),
                    None => ptr::null(),
                };
                let local = sift_preagg_part_dicts(
                    sift_pg_base::pg::held(base.rel),
                    &*part,
                    remap.as_ref(),
                    spec,
                    Cell::from_mut(&mut *dicts).as_slice_of_cells(),
                )?;
                let shares_dicts = bms_iter(spec.dict_leaves.cast()).any(|leaf| !bms_is_member(leaf, local));
                let deletes = if desc.dv_blk != INVALID_BLOCK_NUMBER && !diff.unsettled {
                    Some(Deletes::from_ref(
                        crate::host::sift_dv_read(&*base.rel, &*core::ptr::from_ref(desc).cast(), source.part_id, &rows)
                            .leak(),
                    ))
                } else {
                    None
                };
                Ok::<_, SiftError>((remap, local.cast_const(), shares_dicts, deletes))
            })??;
            let mut compared = Self {
                diff,
                remap,
                dicts,
                local,
                shares_dicts,
                deletes,
                prior: None,
                payloads: Vec::new(),
                predicate: None,
            };
            if let Some(first) = diff.previous.next_of(desc.part_gen, &mut { first })? {
                compared.prior = compared.prior_deletes(&first)?;
            }
            Ok(compared)
            };
        }

    fn prior_deletes(&mut self, first: &SiftDerivedRecord) -> Result<Option<Deletes<'a>>, SiftError> {
        let other = SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_BATCH_DV | SIFT_DERIVED_UNSETTLED_DV;
        if first.link.derived_gen == 0 || first.link.flags & other != 0 || first.link.src_ndead == 0 {
            return Ok(None);
        }
        let diff = self.diff;
        let (index, granules) = (diff.inputs.index.as_ptr(), diff.granules);
        if !diff.by_granule {
            // SAFETY: `DeleteDiff::open` promises that the inputs are valid.
            return unsafe { part_deletes(&*index, first, granules) };
        }
        let payload = self.payload(first)?.part;
        // SAFETY: as above, and both parts are open.
        let raw: *const sift_pg_f2_storage::storage::l0::delvec::CDv = guard(|| unsafe {
            let base = (*diff.part).hdr();
            sift_preagg_packed_dv(&*index, first, &*payload, base.ngranules, base.nrows, granules.first())
        })?
        .cast_const()
        .cast();
        // SAFETY: `sift_preagg_packed_dv` allocates in the current context, which outlives `'a`.
        Ok(unsafe { raw.as_ref().map(|dv| Deletes::from_ref(dv)) })
    }

    fn payload(&mut self, record: &SiftDerivedRecord) -> Result<&mut DeletePayload<'a>, SiftError> {
        let derived_gen = record.link.derived_gen;
        let at = match self.payloads.iter().rposition(|payload| payload.derived_gen == derived_gen) {
            Some(at) => at,
            None => {
                let index = self.diff.inputs.index.as_ptr();
                // SAFETY: the index is open, and the record describes one of its parts.
                let part = guard(|| sift_part_open_desc(index, &record.part, 0))?;
                self.payloads.push(DeletePayload { derived_gen, part, dicts_match: None, deletes: None });
                self.payloads.len() - 1
            }
        };
        Ok(&mut self.payloads[at])
    }

    /// Whether the codes of a payload mean the same strings as those of the base.
    fn dicts_match(&mut self, record: &SiftDerivedRecord) -> Result<bool, SiftError> {
        if record.link.flags & SIFT_DERIVED_BASE_DICT_REF != 0 {
            return Ok(self.local.is_null());
        }
        if !self.shares_dicts {
            return Ok(true);
        }
        let (diff, local, dicts) = (self.diff, self.local, self.dicts);
        let payload = self.payload(record)?;
        if let Some(same) = payload.dicts_match {
            return Ok(same);
        }
        let index = diff.inputs.index.as_ptr();
        // SAFETY: `DeleteDiff::open` promises that the inputs are valid, and the payload is open.
        let same = dicts_match(index, record, payload.part, diff.spec, local, dicts)?;
        payload.dicts_match = Some(same);
        Ok(same)
    }

    /// The deletes that a payload was made without.
    fn payload_deletes(&mut self, record: &SiftDerivedRecord) -> Result<Option<Deletes<'a>>, SiftError> {
        if record.link.src_ndead == 0 || record.link.flags & SIFT_DERIVED_UNSETTLED_DV != 0 {
            return Ok(None);
        }
        let (index, granules) = (self.diff.inputs.index.as_ptr(), self.diff.granules);
        let payload = self.payload(record)?;
        if let Some(deletes) = payload.deletes {
            return Ok(deletes);
        }
        let first = (record.granule - record.slice_offset()) as usize;
        let Some(granules) = granules.get(first..) else {
            return Err(SiftError::invariant("a derived record is about granules that its source does not have"));
        };
        // SAFETY: the index and the payload are open.
        let raw: *const sift_pg_f2_storage::storage::l0::delvec::CDv = guard(|| unsafe {
            let part = (*payload.part).hdr();
            sift_preagg_packed_dv(&*index, record, &*payload.part, part.ngranules, part.nrows, granules.first())
        })?
        .cast_const()
        .cast();
        // SAFETY: `sift_preagg_packed_dv` allocates in the current context, which outlives `'a`.
        let deletes = unsafe { raw.as_ref().map(|dv| Deletes::from_ref(dv)) };
        payload.deletes = Some(deletes);
        Ok(deletes)
    }

    fn dead_rows(deletes: Option<Deletes<'_>>, g: u32) -> u64 {
        deletes.map_or(0, |d| d.dead_count(g) as u64)
    }

    /// Marks those granules of a record that changed since it was made, and says why.
    fn record(
        &mut self,
        record: &SiftDerivedRecord,
        granules: Range<u32>,
        dirty: &mut [u64],
    ) -> Result<u16, SiftError> {
        let (link, part, unsettled) = (&record.link, &self.diff.source.part, self.diff.unsettled);
        let has = |flag| link.flags & flag != 0;
        if link.derived_gen == 0 || has(SIFT_DERIVED_GRANULE_PAYLOAD) || !self.dicts_match(record)? {
            mark_granules(dirty, granules);
            return Ok(SIFT_DREBUILD_DICT_OR_META);
        }
        let own_deletes = has(SIFT_DERIVED_BATCH_DV);
        let dv_gen = if part.dv_blk == INVALID_BLOCK_NUMBER { 0 } else { part.dv_gen };
        if own_deletes && !unsettled && !has(SIFT_DERIVED_UNSETTLED_DV) {
            if link.src_dv_gen == dv_gen && u64::from(link.src_ndead) == part.ndead {
                return Ok(0);
            }
            if link.src_dv_gen <= dv_gen && record.part.ndead > 0 {
                let dead: u64 = granules.clone().map(|g| Self::dead_rows(self.deletes, g)).sum();
                if dead == record.part.ndead {
                    return Ok(0);
                }
                if granules.len() == 1 && self.diff.spec.predicate.is_null() {
                    mark_granules(dirty, granules);
                    return Ok(SIFT_DREBUILD_DV);
                }
            }
        }
        let stored = if own_deletes { self.payload_deletes(record)? } else { self.prior };
        let first = if own_deletes { record.granule - record.slice_offset() } else { 0 };
        let mut reasons = 0;
        for g in granules {
            let equal = || Deletes::granules_equal(stored, g - first, self.deletes, g);
            let clean = (own_deletes || Self::dead_rows(stored, g) == 0)
                && (equal() || self.excludes_deleted(g, stored, g - first)?);
            if !clean {
                mark_granules(dirty, g..g + 1);
                reasons |= if unsettled { SIFT_DREBUILD_UNSETTLED_DV } else { SIFT_DREBUILD_DV };
            }
        }
        Ok(reasons)
    }

    /// Whether the rows deleted since are only ones that the predicate of the index leaves out.
    fn excludes_deleted(&mut self, g: u32, stored: Option<Deletes<'_>>, stored_slot: u32) -> Result<bool, SiftError> {
        if self.diff.spec.predicate.is_null() || self.deletes.is_none() || self.diff.inputs.heap.is_null() {
            return Ok(false);
        }
        if self.predicate.is_none() {
            let DeleteDiff { inputs, spec, part, .. } = *self.diff;
            // SAFETY: the part is open, as in `open`, and the heap is there.
            let filter = RowFilter::open(inputs.heap, inputs.base, spec, part.cast(), self.remap)?;
            self.predicate = Some(filter);
        }
        let Some(rows) = &self.predicate else {
            return Ok(false);
        };
        let granule = &self.diff.granules[g as usize];
        // SAFETY: the filter is of this part, which is open, and so are the deletes.
        rows.passes_no_new_delete(g, granule, (stored, stored_slot), self.deletes)
    }

    fn close(self) -> Result<(), SiftError> {
        self.predicate.map_or(Ok(()), RowFilter::close)
    }
}
