//! Whether the summaries of the sources of a merge already hold what the merge wrote into the new part.
use super::*;
use crate::f2::consts::{
    F2C_PV_FOLDED_MATCHES, SIFT_CLNG_DELTA_FOLDED, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_PAYLOAD,
};
use crate::f2::preagg::common::{SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV};
use crate::host::sift_part_section;
use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::shared::CSiftCompactLineageView;
use sift_abi::ffi::CSiftGranuleState;
use sift_f2_preagg::cd_stamp::{
    CdFoldedHeaderCheckArgs, CdGranuleDelta, cd_folded_gran_matches, cd_folded_header_check,
};
use sift_f2_preagg::merge_plan::is_gran_dv_clean;
use sift_f2_wire::abi_structs_abi_types::CSiftCompactLineageSrc;
use sift_pg_base::guard::free_opt;
use sift_pg_f2_storage::storage::l0::delvec_wire::settled_dead_rows;

/// The changes of columns that a merge wrote into the granules of a part.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FoldedDeltas<'a> {
    index: *mut HostRel,
    att_bloom: u64,
    /// What each granule took in, if the index reads one of the columns.
    states: Option<GranuleStates<'a>>,
}

fn has_delta(state: &&CSiftGranuleState) -> bool {
    state.flags & SIFT_GSTATE_HAS_DELTA != 0
}

impl<'a> FoldedDeltas<'a> {
    crate::scope::store::pg::pg_safe_methods! {
            /// Returns `None` when it is not known what the granules of `part` took in.
            ///
            /// # Safety
            /// The relations stay open for `'a`, `part` is an open part of the base, and `lineage` is what is known of it.
            /// The current context outlives `'a`.
            pub(crate) open(index: *mut HostRel, spec: &CPreaggIndexSpec, base_rel: *mut HostRel, part: *const CSiftPart, lineage: &CSiftCompactLineageView,) -> Result<Option<Self>, SiftError> => {
    let att_bloom = spec.att_bloom;
            let header = &lineage.hdr;
            if header.flags & SIFT_CLNG_DELTA_FOLDED == 0 || header.folded_att_bloom & att_bloom == 0 {
                return Ok(Some(Self { index, att_bloom, states: None }));
            }
            let known = lineage.event_folded_gs.cast_const();
            // SAFETY: the caller upholds the same contract.
            let states = {
                let header = if known.is_null() {
                    read_granule_states(&*base_rel, part.as_ref())?
                        .and_then(|data| sift_pg_base::pg::borrow::PgRef::from_raw(data.into_raw().cast()))
                } else {
                    sift_pg_base::pg::borrow::PgRef::from_raw(known.cast())
                };
                GranuleStates::from_section(header)
            };
            Ok(states.map(|states| Self { index, att_bloom, states: Some(states) }))
            };
        }

    pub(crate) const fn is_relevant(&self) -> bool {
        self.states.is_some()
    }

    pub(crate) fn states(&self) -> &'a [CSiftGranuleState] {
        self.states.map_or(&[], |states| states.entries())
    }

    /// The change that the granule at `slot` of the part took in, or an error when its columns are not known.
    fn merged_at(&self, states: GranuleStates<'_>, slot: u32) -> Result<Option<CdGranuleDelta>, UnknownColumns> {
        let Some(state) = states.find(slot).filter(has_delta) else {
            return Ok(None);
        };
        if state.col_count == 0 {
            return Err(UnknownColumns);
        }
        let digest = states.column_digest(state, self.att_bloom);
        Ok(digest.map(|(h0, h1)| CdGranuleDelta {
            flags: state.flags,
            digest: CdDigest { delta_cut: state.delta_cut, h0, h1 },
        }))
    }

    /// Whether a summary of some granules of `source` is true of them after the merge. The first granule of the source
    /// is at `first_slot` of the part. `dv_aligned` says that later deletes of the source are known to be in the summary.
    ///
    /// # Safety
    /// The record is one of the index.
    pub(crate) fn matches(
        &self,
        record: &SiftDerivedRecord,
        source: &CSiftCompactLineageSrc,
        first_slot: u32,
        granules: Range<u32>,
        dv_aligned: bool,
    ) -> Result<bool, SiftError> {
        f2c_phase_visit(F2C_PV_FOLDED_MATCHES);
        let link = &record.link;
        let verdict = cd_folded_header_check(CdFoldedHeaderCheckArgs {
            payload_id: link.derived_gen,
            rec_flags: link.flags,
            rec_is_slice: record.is_slice(),
            logical_start: record.granule,
            range_len: record.granule_span(),
            start_g: granules.start,
            span: granules.len() as u32,
            rec_dv_gen: link.src_dv_gen,
            rec_ndead: link.src_ndead,
            src_dv_gen: source.dv_gen,
            src_ndead: source.ndead,
            relevant_fold: self.is_relevant(),
            dv_aligned,
        });
        let (None, Some(merged)) = (verdict, self.states) else {
            return Ok(verdict.unwrap_or(false));
        };
        let stamped = link.flags & SIFT_DERIVED_BATCH_CD != 0;
        // SAFETY: the caller upholds the same contract.
        let section = if stamped { self.read_applied(record)? } else { ptr::null_mut() };
        // SAFETY: the section was just read.
        let applied = unsafe { GranuleStates::from_section(sift_pg_base::pg::borrow::PgRef::from_raw(section.cast())) };
        if stamped && applied.is_none() {
            return Ok(false);
        }
        let first = record.slice_offset() + granules.start.saturating_sub(record.granule);
        let same = (first..).zip(granules).all(|(slot, g)| {
            let applied = applied.and_then(|applied| applied.find(slot)).filter(has_delta).map(|state| {
                let digest = CdDigest { delta_cut: state.delta_cut, h0: state.hash_lo, h1: state.hash_hi };
                CdGranuleDelta { flags: state.flags, digest }
            });
            self.merged_at(merged, first_slot + g).is_ok_and(|merged| cd_folded_gran_matches(merged, applied))
        });
        // SAFETY: nothing refers to the section any more.
        unsafe { free_opt(section) };
        Ok(same)
    }

    fn read_applied(&self, record: &SiftDerivedRecord) -> Result<*mut c_void, SiftError> {
        // SAFETY: the caller has the index open.
        unsafe {
            let part = guard(|| sift_part_open_desc(self.index, &record.part, SIFT_DERIVED_PART_ID))?;
            Ok(read_granule_states(sift_pg_base::pg::held(self.index), part.as_ref())?
                .map_or(ptr::null_mut(), |s| s.into_raw().cast()))
        }
    }

    /// Whether a summary of one granule of `source` is true of it after the merge. `granule_flags` say what the merge
    /// did with it, and `dv_miss` that the summary was made with other deletes than the source had.
    ///
    /// # Safety
    /// As for [`matches`](Self::matches).
    pub(crate) fn clean(
        &self,
        record: &SiftDerivedRecord,
        source: &CSiftCompactLineageSrc,
        granule_flags: u32,
        first_slot: u32,
        granule: u32,
        dv_miss: bool,
    ) -> Result<bool, SiftError> {
        let link = &record.link;
        let merged = self.states.and_then(|states| states.find(first_slot + granule));
        // SAFETY: the caller upholds the same contract.
        Ok((!dv_miss || is_gran_dv_clean(link.src_dv_gen, link.src_ndead, granule_flags, merged))
            && self.matches(record, source, first_slot, granule..granule + 1, true)?)
    }
}

/// A granule took in changes of columns that are not recorded.
struct UnknownColumns;

/// Whether the summaries of a source of a merge together left out all the deletes that it had.
///
/// # Safety
/// The index is open.
pub(crate) fn deletes_aligned(
    index: &HostRel,
    ledger: &SiftDerivedLedger,
    source: &CSiftCompactLineageSrc,
) -> Result<bool, SiftError> {
    const UNUSABLE: u32 = SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_GRANULE_PAYLOAD;
    if source.ngranules == 0 || ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
        return Ok(false);
    }
    let (mut covered, mut dead) = (0, 0);
    let mut seen_target = source.ndead == 0;
    let mut at = ledger.lower(source.src_gen)?;
    while let Some(record) = ledger.next_of(source.src_gen, &mut at)? {
        let (link, span, slot) = (&record.link, record.granule_span(), record.slice_offset());
        if link.derived_gen == 0
            || span == 0
            || record.granule != covered
            || link.flags & (UNUSABLE | SIFT_DERIVED_BATCH_DV) != SIFT_DERIVED_BATCH_DV
            || link.src_dv_gen > source.dv_gen
            || link.src_ndead > source.ndead
        {
            return Ok(false);
        }
        seen_target |= link.src_dv_gen == source.dv_gen && link.src_ndead == source.ndead;
        // SAFETY: the caller has the index open, and the record is one of it.
        let Some(own) = slice_dead_rows(index, &record, source, slot..slot.saturating_add(span))? else {
            return Ok(false);
        };
        dead += own;
        covered += span;
    }
    Ok(covered == source.ngranules && seen_target && dead == u64::from(source.ndead))
}

crate::scope::store::pg::pg_safe_fns! {
    /// How many rows some granules of a stored part left out, unless its deletes cannot be compared with those of `source`.
    slice_dead_rows(index: &HostRel, record: &SiftDerivedRecord, source: &CSiftCompactLineageSrc, slots: Range<u32>,) -> Result<Option<u64>, SiftError> => {
let (tag, mut len) = (SiftSectionTag::SecDelvec as u16, 0);
    // SAFETY: the caller has the index open.
    let (listed, list) = guard(|| {
        let part = sift_part_open_desc(index.as_ptr(), &record.part, SIFT_DERIVED_PART_ID);
        let listed = !sift_part_section(part, tag).is_null();
        (listed, if listed { sift_part_read_section(index.as_ptr(), part, tag, &mut len) } else { ptr::null_mut() })
    })?;
    if !listed {
        return Ok(Some(0));
    }
    // SAFETY: the list was read with its length, and nothing refers to it afterwards.
    {
        let dead = settled_dead_rows(opt_slice(list.cast(), len as usize), source.src_gen, source.dv_gen, slots);
        free_opt(list);
        Ok(dead)
    }
    };
}
