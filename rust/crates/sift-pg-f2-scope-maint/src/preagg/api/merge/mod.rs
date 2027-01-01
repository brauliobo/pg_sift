//! Makes the summaries of a base part that a merge wrote from those of the parts that went into it.
mod global;
mod inputs;
mod list;
mod lookups;
mod relink;

use super::super::corr::SiftPreaggCorrFilterC;
use super::super::distinct::SiftDictEnc;
use super::super::payload::{Payload, PayloadSection, PayloadShape};
use super::abi::{CDerivedBase, CPart};
use super::am::sift_col_meta_read;
use super::build_cube::CubeJob;
use super::cd_stamp::FoldedDeltas;
use super::delta_merge::sift_preagg_plan_keeps_fact_lists;
use crate::f2::consts::{
    F2C_PV_PREAGG_INDEX_MERGE, SIFT_CLNG_WHOLE_PARTS, SIFT_DERIVED_BATCH_DV, SIFT_F24_LOGICAL_LINEAGE,
    SIFT_PREAGG_GLOBAL, SIFT_PSTREAM_EXTREMA,
};
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP, SIFT_DERIVED_BASE_DICT_REF,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_HAS_WHERE_EXC,
    SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_RETAINED, SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV,
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, f2c_phase_visit, sift_part_granule_dir, sift_part_open_desc,
};
use crate::host::{
    sift_compact_lineage_dict_map, sift_compact_lineage_read_desc, sift_transform_preagg_corrs_free,
    sift_transform_read_preagg_corrs,
};
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::dict::part_dictionary;
use crate::shared::{CSiftCompactLineageGran, CSiftCompactLineageView, CSiftTransformPreaggCorrs, SiftPartDesc};
use core::cell::OnceCell;
use core::ffi::{c_int, c_void};
use core::ops::Range;
use core::ptr;
use inputs::{Corrections, MergeInputs, section_granules};
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::handles::SiftDerivedBase;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_preagg::merge_plan::validate_col_lineage_granules;
use sift_f2_preagg::spec_parse::concat_lineage_gmap;
use sift_f2_wire::abi_structs_abi_types::CSiftCompactLineageSrc;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;

pub(crate) use global::merge_global;

/// What is known of the parts that a merge read, and of where their granules went.
#[derive(Clone, Copy)]
struct MergeLineage<'a> {
    view: &'a CSiftCompactLineageView,
    sources: &'a [CSiftCompactLineageSrc],
}

impl<'a> MergeLineage<'a> {
    /// # Safety
    /// The view was filled, and stays in place for `'a`.
    unsafe fn new(view: &'a CSiftCompactLineageView) -> Self {
        // SAFETY: a filled view has this many sources.
        Self { view, sources: unsafe { opt_slice(view.sources, view.hdr.nsources as usize) } }
    }

    /// Which column values each granule of the part was written with, if that is known.
    fn blooms(&self) -> Option<&'a [u64]> {
        let of_parts = self.view.gran_att_bloom;
        // SAFETY: a filled view has one for each granule, or none.
        (!of_parts.is_null()).then(|| unsafe { opt_slice(of_parts, self.view.hdr.ngranules as usize) })
    }

    fn granules(&self) -> Option<&'a [CSiftCompactLineageGran]> {
        // SAFETY: as in `blooms`.
        (!self.view.grans.is_null()).then(|| unsafe { opt_slice(self.view.grans, self.view.hdr.ngranules as usize) })
    }

    /// The map from the codes that a source has for a column to those of the part. It is null if they are the same.
    /// Returns `None` if a code of the source has no place in the part.
    fn codes(&self, source: u32, leaf: c_int) -> Result<Option<*const u32>, SiftError> {
        let (view, mut unmapped, mut ncodes) = (ptr::from_ref(self.view), false, 0);
        // SAFETY: the view was filled.
        let codes =
            guard(|| unsafe { sift_compact_lineage_dict_map(view, source, leaf as u16, &mut unmapped, &mut ncodes) })?;
        Ok(if unmapped { None } else { Some(codes) })
    }

    /// The first granule of a source, if the granules of all sources were put behind each other.
    fn first_slot(&self, source: u32) -> u32 {
        self.sources[..source as usize].iter().map(|source| source.ngranules).sum()
    }
}

/// A base part that a merge wrote, with what its summaries can be made from.
struct PreaggMergeJob<'a> {
    cubes: CubeJob<'a>,
    cx: McxtRef<'a>,
    part: &'a CPart,
    lineage: MergeLineage<'a>,
    folded: FoldedDeltas<'a>,
    /// The rows that the merge dropped or changed.
    corrections: Option<&'a CSiftTransformPreaggCorrs>,
    previous: &'a SiftDerivedLedger,
    dir: OnceCell<&'a [CSiftGranuleDesc]>,
}

impl<'a> PreaggMergeJob<'a> {
    fn has_lookup(&self) -> bool {
        !self.cubes.spec.lookup.decl.is_null()
    }

    fn by_granule(&self) -> bool {
        self.cubes.spec.granularity == SIFT_PREAGG_GRANULE as i32
    }

    /// The columns whose values the summaries have as codes.
    fn dict_leaves(&self) -> impl Iterator<Item = c_int> + use<'a> {
        // SAFETY: the set belongs to the spec.
        unsafe { bms_iter(self.cubes.spec.dict_leaves.cast()) }
    }

    fn granules(&self) -> Result<&'a [CSiftGranuleDesc], SiftError> {
        if let Some(granules) = self.dir.get() {
            return Ok(granules);
        }
        let (rel, part) = (self.cubes.base.rel, self.part);
        // SAFETY: the base is open, and its part has a descriptor for each granule.
        let granules = guard(|| unsafe {
            opt_slice(sift_part_granule_dir(rel, ptr::from_ref(part).cast()), part.hdr().ngranules as usize)
        })?;
        Ok(self.dir.get_or_init(|| granules))
    }

    fn rows(&self, granules: Range<u32>) -> Result<u64, SiftError> {
        let of_range = &self.granules()?[granules.start as usize..granules.end as usize];
        Ok(of_range.iter().map(|granule| u64::from(granule.nrows)).sum())
    }

    /// The dictionary that the part has for a column, or null.
    fn dictionary(&self, leaf: c_int) -> Result<*mut SiftDictEnc, SiftError> {
        let (rel, part) = (self.cubes.base.rel, ptr::from_ref(self.part).cast());
        // SAFETY: the base is open, and the part is one of it.
        unsafe { part_dictionary(&*rel, part, leaf) }
    }

    fn shape(&self, rows: u64, ngranules: u32) -> PayloadShape {
        PayloadShape {
            level: u16::from(self.cubes.part.level),
            ncols: self.cubes.spec.plan.ncols,
            rows,
            ngranules,
            granule_rows: self.part.hdr().granule_rows,
        }
    }

    /// Where each granule of the part was before the merge, or `None` if that is not known.
    fn granule_map(&self) -> Result<Option<&'a [CSiftCompactLineageGran]>, SiftError> {
        let (hdr, sources, ngranules) = (&self.lineage.view.hdr, self.lineage.sources, self.cubes.part.ngranules);
        if ngranules == 0 {
            return Ok(None);
        }
        if hdr.flags & SIFT_CLNG_GRANULE_MAP != 0 {
            let granules = self.lineage.granules().filter(|granules| granules.len() == ngranules as usize);
            let is_known = |granule: &CSiftCompactLineageGran| {
                granule.flags & SIFT_CLNG_GRAN_EXACT == 0 || (granule.src_idx as usize) < sources.len()
            };
            return Ok(granules.filter(|granules| granules.iter().all(is_known)));
        }
        if hdr.flags & SIFT_CLNG_GRANULE_CONCAT as u32 == 0 {
            return Ok(None);
        }
        let counts: Vec<u32> = sources.iter().map(|source| self.stored_granules(source)).collect::<Result<_, _>>()?;
        let Some(map) = concat_lineage_gmap(&counts, ngranules) else {
            return Ok(None);
        };
        Ok(Some(self.cx.alloc_slice(&map.collect::<Vec<_>>())?))
    }

    /// The granules of a source, from its records if the merge did not say how many there were.
    fn stored_granules(&self, source: &CSiftCompactLineageSrc) -> Result<u32, SiftError> {
        let mut count = source.ngranules;
        if count == 0 {
            let mut at = self.previous.lower(source.src_gen)?;
            while let Some(record) = self.previous.next_of(source.src_gen, &mut at)? {
                count += record.granule_span();
            }
        }
        Ok(count)
    }

    /// Whether the summaries of a source are in more than one payload, or cannot be cut by granule.
    fn has_sliced_source(&self) -> Result<bool, SiftError> {
        for source in self.lineage.sources {
            let whole = self.previous.find(source.src_gen)?.is_some_and(|(_, record)| {
                !record.is_slice()
                    && record.granule_span() == source.ngranules
                    && (source.ngranules <= 1 || record.link.flags & SIFT_DERIVED_PART_PARTIALS != 0)
            });
            if !whole {
                return Ok(true);
            }
        }
        Ok(false)
    }

    unsafe fn merge<'b: 'a>(&self, build: &mut SiftDerivedBuild<'b>) -> Result<bool, SiftError> {
        let granularity = self.cubes.spec.granularity;
        let links_granules = build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let relinks = self.by_granule()
            || self.has_lookup()
            || (granularity == SIFT_PREAGG_PART as i32
                && self.previous.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                && links_granules
                && self.has_sliced_source()?);
        // SAFETY: the caller upholds the same contract.
        unsafe {
            if !relinks {
                return merge_whole(self, build);
            }
            if (self.by_granule() || links_granules) && relink::relink(self, build)? {
                return Ok(true);
            }
            Ok(!self.by_granule() && self.has_lookup() && list::merge_lists(self, build)?)
        }
    }
}

pub unsafe extern "C" fn sift_preagg_index_merge(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *const SiftDerivedBase,
    opaque: *const c_void,
    source: *const SiftDerivedSourcePart,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuild<'_>,
) -> bool {
    f2c_phase_visit(F2C_PV_PREAGG_INDEX_MERGE);
    // SAFETY: the caller has the relations open, and passes the spec of the index, one of the parts of the base, the
    // published ledger or null, and the build.
    unsafe {
        crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || {
            let Some(previous) = previous.as_ref() else {
                return Ok(false);
            };
            let cubes = CubeJob::new(heap, &*index, &*base.cast::<CDerivedBase>(), &*opaque.cast(), &*source);
            let desc = cubes.part;
            let as_merged = !(*source).patched
                && desc.dv_blk == INVALID_BLOCK_NUMBER
                && desc.ndead == 0
                && desc.col_delta_nblocks == 0;
            Ok(as_merged && merge_source(cubes, previous, &mut *build)?)
        })
    }
}

/// Appends the summaries of a part to the ledger, if they can be made from those of its sources.
unsafe fn merge_source(
    cubes: CubeJob<'_>,
    previous: &SiftDerivedLedger,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<bool, SiftError> {
    let CubeJob { index, base, spec, part: desc, part_id, .. } = cubes;
    let mut view = CSiftCompactLineageView::default();
    // SAFETY: the caller upholds the same contract, and the current context outlives the call.
    unsafe {
        let (cx, base_desc) = (McxtRef::from_raw(ptr::null_mut()), ptr::from_ref(desc).cast());
        let ledger = ptr::from_ref(previous).cast();
        if !guard(|| sift_compact_lineage_read_desc(&*base.rel, base_desc, part_id, ledger, &mut view))? {
            return Ok(false);
        }
        let lineage = MergeLineage::new(&view);
        if carry_unread_columns(&cubes, lineage, previous, build)? {
            return Ok(true);
        }
        let part = guard(|| &*sift_part_open_desc(base.rel, desc, part_id).cast::<CPart>())?;
        let base_part = ptr::from_ref(part).cast();
        let Some(folded) = FoldedDeltas::open(index.as_ptr(), spec, base.rel, base_part, &view)? else {
            return Ok(false);
        };
        let mut stored = CSiftTransformPreaggCorrs::new_zeroed();
        let has_corrections = guard(|| {
            sift_col_meta_read(base.rel).compat_flags & SIFT_F24_LOGICAL_LINEAGE != 0
                && sift_transform_read_preagg_corrs(Some(&*base.rel), base_part.cast(), ledger, &mut stored)
        })?;
        let corrections = has_corrections.then_some(&stored);
        let job = PreaggMergeJob { cubes, cx, part, lineage, folded, corrections, previous, dir: OnceCell::new() };
        let merged = job.merge(build)?;
        if merged && let Some(corrections) = corrections {
            build.ledger.corr_ack_seq = build.ledger.corr_ack_seq.max(corrections.max_seq);
        }
        guard(|| sift_transform_preagg_corrs_free(&mut stored))?;
        Ok(merged)
    }
}

/// Takes over a stored record for the part `desc`, in which its granules have no deletes.
const fn moved(record: &SiftDerivedRecord, desc: &SiftPartDesc) -> SiftDerivedRecord {
    let mut moved = *record;
    moved.link.src_gen = desc.part_gen;
    (moved.link.src_dv_gen, moved.link.src_ndead) = (0, 0);
    moved.link.flags &= !SIFT_DERIVED_RETAINED;
    moved
}

/// Links the summaries of the one source of a part, if only columns that the index does not read were changed.
fn carry_unread_columns(
    cubes: &CubeJob<'_>,
    lineage: MergeLineage<'_>,
    previous: &SiftDerivedLedger,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<bool, SiftError> {
    const MERGE_UNUSABLE: u32 =
        SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BATCH_CD;
    let (spec, desc, hdr) = (cubes.spec, cubes.part, &lineage.view.hdr);
    if spec.att_bloom == 0
        || !spec.lookup.decl.is_null()
        || desc.ngranules == 0
        || hdr.ngranules != desc.ngranules
        || hdr.out_nrows != desc.nrows
    {
        return Ok(false);
    }
    let (Some(granules), Some(blooms)) = (lineage.granules(), lineage.blooms()) else {
        return Ok(false);
    };
    let Some(source) = validate_col_lineage_granules(granules, blooms, hdr.nsources, spec.att_bloom) else {
        return Ok(false);
    };
    let src_gen = lineage.sources[source as usize].src_gen;
    let by_granule = previous.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
    let (mut carried, mut covered, mut rows) = (Vec::new(), 0, 0);
    let mut at = previous.lower(src_gen)?;
    while let Some(record) = previous.next_of(src_gen, &mut at)? {
        let link = &record.link;
        if link.derived_gen == 0 || link.flags & MERGE_UNUSABLE != 0 || link.src_dv_gen != 0 || link.src_ndead != 0 {
            return Ok(false);
        }
        if link.flags & SIFT_DERIVED_BASE_DICT_REF != 0 {
            // SAFETY: the set belongs to the spec.
            for leaf in unsafe { bms_iter(spec.dict_leaves.cast()) } {
                if lineage.codes(source, leaf)?.is_none_or(|codes| !codes.is_null()) {
                    return Ok(false);
                }
            }
        }
        covered += if by_granule { record.granule_span() } else { desc.ngranules };
        rows += record.part.nrows;
        carried.push(moved(&record, desc));
    }
    if carried.is_empty() || covered != desc.ngranules || rows != desc.nrows {
        return Ok(false);
    }
    for record in &carried {
        build.append(record, true)?;
    }
    build.count_carried_rows(desc.nrows);
    Ok(true)
}

/// Merges the one summary that each source has.
unsafe fn merge_whole(job: &PreaggMergeJob<'_>, build: &mut SiftDerivedBuild<'_>) -> Result<bool, SiftError> {
    let (spec, desc, hdr) = (job.cubes.spec, job.cubes.part, &job.lineage.view.hdr);
    let sources = job.lineage.sources;
    if spec.ncond_streams > 0 || hdr.flags & SIFT_CLNG_WHOLE_PARTS == 0 || hdr.out_nrows != desc.nrows {
        return Ok(false);
    }
    let mut records = Vec::with_capacity(sources.len());
    let (mut filters, mut first, mut rows) = (Vec::new(), 0, 0);
    for source in sources {
        let Some(record) = previous_summary(job, source)? else {
            return Ok(false);
        };
        let Some(filter) = correction_filter(job, &record, source, first)? else {
            return Ok(false);
        };
        filters.extend(filter);
        first += source.ngranules;
        rows += if source.live_rows != 0 || source.ndead != 0 { source.live_rows } else { record.part.nrows };
        records.push(record);
    }
    let has = |flag: u32| records.iter().map(move |record| record.link.flags & flag != 0);
    let base_dicts = has(SIFT_DERIVED_BASE_DICT_REF).all(|of_base| of_base);
    let concat = hdr.flags & SIFT_CLNG_GRANULE_CONCAT as u32 != 0;
    let can_roll_up = concat
        && first == desc.ngranules
        && sources.iter().zip(has(SIFT_DERIVED_PART_PARTIALS)).all(|(source, has)| has || source.ngranules == 1);
    let keeps_facts = sift_preagg_plan_keeps_fact_lists(&spec.plan);
    let wants_partials = spec.granularity == SIFT_PREAGG_PART as i32
        && desc.ngranules > 1
        && (spec.stream_caps.summary_flags & SIFT_PSTREAM_EXTREMA != 0
            || keeps_facts
            || has(SIFT_DERIVED_PART_PARTIALS).any(|has| has));
    if rows != desc.nrows
        || (!base_dicts && has(SIFT_DERIVED_BASE_DICT_REF).any(|of_base| of_base))
        || (wants_partials && keeps_facts && !can_roll_up)
    {
        return Ok(false);
    }
    let corrections =
        job.corrections.filter(|_| !filters.is_empty()).map(|rows| Corrections { rows, filters: &filters });
    let partials = wants_partials && can_roll_up;
    // SAFETY: the caller upholds the same contract.
    let merged = guard(|| unsafe { write_whole(job, &records, base_dicts, partials, corrections, build) })??;
    let Some(mut record) = merged else {
        return Ok(false);
    };
    let global = spec.granularity == SIFT_PREAGG_GLOBAL && has(SIFT_DERIVED_GLOBAL_MEMBER).all(|member| member);
    if filters.is_empty() && global && !records.is_empty() {
        record.link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
        build.repacked_global_delta += records.len() as c_int - 1;
    }
    build.append(&record, false)?;
    build.count_copied_rows(desc.nrows);
    Ok(true)
}

/// The record that the summary of a source has, if it has one that can be merged.
fn previous_summary(
    job: &PreaggMergeJob<'_>,
    source: &CSiftCompactLineageSrc,
) -> Result<Option<SiftDerivedRecord>, SiftError> {
    let stored = job.previous.find(source.src_gen)?.map(|(_, record)| record);
    Ok(stored.filter(|record| record.link.flags & SIFT_DERIVED_HAS_WHERE_EXC == 0))
}

/// What has to be corrected in the summary of a source, if anything. Returns `None` if that is not possible.
fn correction_filter(
    job: &PreaggMergeJob<'_>,
    record: &SiftDerivedRecord,
    source: &CSiftCompactLineageSrc,
    first: u32,
) -> Result<Option<Option<SiftPreaggCorrFilterC>>, SiftError> {
    let (link, granules) = (&record.link, 0..source.ngranules);
    // SAFETY: the record is one of the index.
    let matches = |dv_aligned| unsafe { job.folded.matches(record, source, first, granules.clone(), dv_aligned) };
    if matches(false)? {
        return Ok(Some(None));
    }
    let dv_miss = link.src_dv_gen != source.dv_gen || link.src_ndead != source.ndead;
    let cd_miss = job.folded.is_relevant() && !matches(true)?;
    let stamped = link.flags & SIFT_DERIVED_BATCH_CD != 0;
    let can_correct = job.corrections.is_some_and(|corrections| corrections.complete)
        && link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV) == 0
        && !(dv_miss && (link.src_dv_gen != 0 || link.src_ndead != 0))
        && !(cd_miss && stamped)
        && (dv_miss || cd_miss);
    Ok(can_correct.then(|| {
        Some(SiftPreaggCorrFilterC {
            src_gen: source.src_gen,
            gran_lo: 0,
            gran_hi: source.ngranules,
            out_base: first,
            apply_dv: dv_miss,
            apply_cd: cd_miss,
            reject_dv: dv_miss && stamped,
            _pad0: 0,
        })
    }))
}

/// Merges whole summaries into one payload. A guard catches the errors that PostgreSQL raises.
unsafe fn write_whole(
    job: &PreaggMergeJob<'_>,
    records: &[SiftDerivedRecord],
    base_dicts: bool,
    partials: bool,
    corrections: Option<Corrections<'_>>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<Option<SiftDerivedRecord>, SiftError> {
    let CubeJob { index, spec, part: desc, .. } = job.cubes;
    let mode = if job.by_granule() { SIFT_PREAGG_GRANULE } else { SIFT_PREAGG_PART };
    // SAFETY: the caller upholds the same contract, and the records are those of the index.
    unsafe {
        let mut inputs = MergeInputs::open(job.cx, index, spec, records.iter().map(|record| &record.part))?;
        let has_dicts = if base_dicts {
            !inputs.has_images() && inputs.take_base_dicts(job, |at| at as u32)?
        } else {
            inputs.unite_dicts()?
                && match corrections {
                    Some(corrections) => inputs.add_strings(corrections.rows)?,
                    None => true,
                }
        };
        if !has_dicts {
            return Ok(None);
        }
        let Some(summary) = inputs.merge_sections(|_| SiftSectionTag::SecPreagg, mode as u8, corrections)? else {
            return Ok(None);
        };
        let mut record = SiftDerivedRecord::default();
        (record.link.src_gen, record.part.level) = (desc.part_gen, desc.level);
        let links_granules = build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let mut ngranules = section_granules(summary);
        let mut payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, summary));
        if partials {
            let tag_of = |at: usize| {
                let has_partials = records[at].link.flags & SIFT_DERIVED_PART_PARTIALS != 0;
                if has_partials { SiftSectionTag::SecPreaggRollup } else { SiftSectionTag::SecPreagg }
            };
            let Some(rollup) = inputs.merge_sections(tag_of, SIFT_PREAGG_GRANULE as u8, corrections)? else {
                return Ok(None);
            };
            payload.push(PayloadSection::new(SiftSectionTag::SecPreaggRollup, rollup));
            record.link.flags |= SIFT_DERIVED_PART_PARTIALS;
            if links_granules {
                ngranules = section_granules(rollup);
            }
        }
        record.link.flags |= if links_granules { SIFT_DERIVED_BATCH_DV } else { 0 };
        if base_dicts {
            record.link.flags |= SIFT_DERIVED_BASE_DICT_REF;
        } else {
            inputs.push_dicts(&mut payload)?;
        }
        let shape =
            PayloadShape { level: u16::from(desc.level.max(1)), granule_rows: 0, ..job.shape(desc.nrows, ngranules) };
        payload.write(index, shape, &mut record, &mut build.guard)?;
        Ok(Some(record))
    }
}
