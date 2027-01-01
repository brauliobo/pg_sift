//! Folds what changed in a base part into its stored summary, instead of reading the part again.
use super::super::payload::{Payload, PayloadSection, PayloadShape, open_payload};
use super::abi::{CDvGran, CPart, CorrRows};
use super::build_cube::{CubeJob, count_reused};
use super::build_read::sift_preagg_dv_granule_newly_dead;
use super::cd_stamp::{part_deletes, sift_preagg_cd_begin, stamp_section};
use super::delta_merge::sift_preagg_dv_subtract_section;
use super::exec_read::{cd_fold_collect_corrs_exec, patch_cd_section_exec};
use super::row_filter::RowFilter;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_PREAGG_GLOBAL};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_UNSETTLED_DV,
};
use crate::f2::preagg::part::preagg_part_delta_ok;
use crate::f2::preagg::pdl::preagg::{load_column_deltas, store_deletes};
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedRecord};
use crate::shared::SiftPartDesc;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};

use sift_pg_f2_storage::storage::abi::Deletes;
use sift_pg_f2_storage::storage::part::base::api::part_section;

/// A summary with one of these is not of all rows of its part, or cannot be changed alone.
const FOLD_UNUSABLE: u32 = SIFT_DERIVED_HAS_WHERE_EXC | SIFT_DERIVED_BASE_DICT_REF | SIFT_DERIVED_UNSETTLED_DV;

/// Rows of a granule.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FoldDeadRows {
    pub granule: u32,
    pub rows: CountedArray<u16>,
}

/// Rows of a base part that a summary still counts.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DeadPart {
    pub desc: SiftPartDesc,
    pub part_id: u32,
    pub granules: CountedArray<FoldDeadRows>,
}
sift_pg_base::from_zeros!(DeadPart);

/// The rows that a refresh takes out of the summary of the whole index in the end.
#[derive(Debug)]
pub(crate) struct GlobalDeletes {
    pub base: *mut HostRel,
    pub parts: CountedArray<DeadPart>,
}

impl GlobalDeletes {
    const MAX_PARTS: usize = PG_MAX_ALLOC_SIZE / size_of::<DeadPart>();

    /// # Safety
    /// `build` is a refresh of a preaggregate.
    pub(crate) unsafe fn of<'a>(build: &SiftDerivedBuild<'_>) -> Option<&'a Self> {
        // SAFETY: the build of a preaggregate has this state or null, in a context that outlives the refresh.
        unsafe { build.am_state.cast::<Self>().as_ref() }
    }

    /// Copies `part` into the context of the refresh.
    unsafe fn keep(build: &mut SiftDerivedBuild<'_>, base: *mut HostRel, part: &DeadPart) -> Result<(), SiftError> {
        // SAFETY: the context of a build lives as long as its state, which has its arrays for itself.
        unsafe {
            let cx = McxtRef::from_raw(build.guard.context().as_ptr());
            let mut granules = part.granules.to_vec();
            for dead in &mut granules {
                dead.rows = CountedArray::copy_in(cx, &dead.rows)?;
            }
            let part = DeadPart { granules: CountedArray::copy_in(cx, &granules)?, ..*part };
            if build.am_state.is_null() {
                build.am_state = ptr::from_mut(cx.alloc(Self { base, parts: CountedArray::default() })?).cast();
            }
            (*build.am_state.cast::<Self>()).parts.push_sole(cx, part)
        }
    }
}

/// The stored summary of a whole part, which takes in what changed in the part since.
pub(super) struct ChangeFold<'a> {
    pub job: &'a CubeJob<'a>,
    pub old: &'a SiftDerivedRecord,
}

impl<'a> ChangeFold<'a> {
    /// Takes in the changed columns. Returns `false` if the part has to be read again.
    ///
    /// # Safety
    /// Here and below: the relations of the job are open, the record is one of the index, `build` is a refresh of
    /// it, and the current context outlives the call.
    pub(super) unsafe fn columns(&self, build: &mut SiftDerivedBuild<'_>) -> Result<bool, SiftError> {
        let CubeJob { base, spec, part, part_id, .. } = *self.job;
        let (link, has_deletes) = (&self.old.link, part.dv_blk != INVALID_BLOCK_NUMBER);
        let (dv_gen, ndead) = if has_deletes { (part.dv_gen, part.ndead) } else { (0, 0) };
        if spec.granularity == SIFT_PREAGG_GLOBAL
            || spec.ncond_streams > 0
            || !spec.predicate.is_null()
            || !spec.dict_leaves.is_null()
            || link.derived_gen == 0
            || self.old.part.ngranules != 1
            || link.flags & FOLD_UNUSABLE != 0
            || (link.src_dv_gen, u64::from(link.src_ndead)) != (dv_gen, ndead)
        {
            return Ok(false);
        }
        // SAFETY: the caller upholds the same contract, and a plan of a refresh is a snapshot of the base.
        let (cx, snapshot, opened) = unsafe {
            let cx = McxtRef::from_raw(ptr::null_mut());
            (cx, build.plan, self.job.open_part(cx)?)
        };
        let (stored, granules, remap) = opened;
        if !remap.is_null() {
            return Ok(false);
        }
        let count = granules.len() as u32;
        // SAFETY: as above.
        let changes =
            unsafe { load_column_deltas(&*base.rel, snapshot, part_id, part.part_gen, count, spec.att_bloom) }?;
        if changes.is_null() {
            return Ok(false);
        }
        let work = PgMemCtx::growing(cx, c"sift preagg cd fold")?;
        // SAFETY: as above.
        work.mcxt().switch(|| unsafe { self.fold_columns(work.mcxt(), stored.cast(), granules, changes, build) })
    }

    unsafe fn fold_columns(
        &self,
        cx: McxtRef<'_>,
        stored: *const CPart,
        granules: &[CSiftGranuleDesc],
        changes: *const c_void,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        let CubeJob { index, base, spec, part, .. } = *self.job;
        let (count, scratch) = (granules.len() as u32, PgMemCtx::growing(cx, c"sift preagg cd gran")?);
        let mut digests = sift_preagg_cd_begin(changes, count)?;
        let mut corrections = CorrRows { enabled: true, ..CorrRows::default() };
        let (mut rows, mut bytes) = (0, 0);
        // SAFETY: the caller upholds the same contract, and has the part open. The arrays have an entry for each
        // column and for each granule.
        let (deletes, folds) = unsafe {
            let deletes = self.job.settled_deletes(granules)?;
            let wanted = cx.alloc_zeroed_slice((*base.store).spec.ncols.max(1) as usize)?;
            bms_iter(spec.input_leaves.cast()).for_each(|leaf| wanted[leaf as usize] = true);
            let digests = digests.as_mut().map_or(ptr::null_mut(), |digests| digests.as_mut_ptr());
            let folds = guard(|| {
                cd_fold_collect_corrs_exec(
                    base,
                    &*stored,
                    granules.as_ptr(),
                    part,
                    changes,
                    deletes.map_or(ptr::null(), |dv| core::ptr::from_ref(dv.as_raw())),
                    wanted.as_ptr(),
                    spec.att_bloom,
                    spec.input_leaves.as_ref(),
                    digests,
                    sift_pg_base::pg::context(scratch.mcxt().as_ptr()),
                    &mut corrections,
                    &mut rows,
                    &mut bytes,
                )
            })?;
            (deletes, folds)
        };
        if !folds {
            return Ok(false);
        }
        build.scanned_bytes += bytes;
        if rows == 0 {
            return Ok(false);
        }
        // SAFETY: as above.
        let old_part = unsafe { open_payload(index, &self.old.part) }?;
        let patch = |tag: SiftSectionTag, ngranules, by_granule| {
            // SAFETY: as above, and the corrections are those of the part.
            unsafe {
                let section = part_section(index, &*old_part, tag as u16)?.filter(|section| !section.is_empty());
                let patched = section.map(|section| {
                    guard(|| {
                        let source = part.part_gen;
                        patch_cd_section_exec(spec, section, ngranules, by_granule, source, count, &corrections)
                    })
                });
                Ok::<_, SiftError>(patched.transpose()?.flatten().map(|patched| PayloadSection::new(tag, patched)))
            }
        };
        let Some(summary) = patch(SiftSectionTag::SecPreagg, 1, false)? else {
            return Ok(false);
        };
        let by_granule = build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let mut payload = Payload::new(summary);
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = part.part_gen;
        record.link.src_ndead = self.old.link.src_ndead;
        record.link.src_dv_gen = self.old.link.src_dv_gen;
        record.link.flags = if by_granule { SIFT_DERIVED_BATCH_DV } else { 0 };
        if count > 1 && self.old.link.flags & SIFT_DERIVED_PART_PARTIALS != 0 {
            let Some(partials) = patch(SiftSectionTag::SecPreaggRollup, count, true)? else {
                return Ok(false);
            };
            payload.push(partials);
            record.link.flags |= SIFT_DERIVED_PART_PARTIALS;
        }
        // SAFETY: as above.
        let stamps = unsafe {
            if part.dv_blk != INVALID_BLOCK_NUMBER {
                payload.push_copy(index, old_part, SiftSectionTag::SecDelvec)?;
            }
            stamp_section(index, digests.as_deref(), deletes, part, 0..count)?
        };
        if let Some((stamps, has_changes)) = stamps {
            payload.push(stamps);
            record.link.flags |= if has_changes { SIFT_DERIVED_BATCH_CD } else { 0 };
        }
        payload.write_source(index, self.shape(if by_granule { count } else { 1 }), &mut record, build)?;
        build.append(&record, false)?;
        self.count_rows(rows, build);
        Ok(true)
    }

    /// Takes out the rows that were deleted. Returns `false` if the part has to be read again.
    pub(super) unsafe fn deletes(&self, build: &mut SiftDerivedBuild<'_>) -> Result<bool, SiftError> {
        let CubeJob { heap, index, base, spec, part, .. } = *self.job;
        let (link, known) = (&self.old.link, u64::from(self.old.link.src_ndead));
        let fits = part.ndead.checked_sub(known).is_some_and(|new| preagg_part_delta_ok(part.nrows, new));
        if spec.ncond_streams > 0
            || !self.job.has_settled_deletes()
            || part.ndead == 0
            || link.derived_gen == 0
            || link.flags & (FOLD_UNUSABLE | SIFT_DERIVED_PART_PARTIALS) != 0
            || (link.src_dv_gen == 0 && known != 0)
            || !fits
        {
            return Ok(false);
        }
        // SAFETY: the caller upholds the same contract.
        unsafe {
            let (stored, granules, remap) = self.job.open_part(McxtRef::from_raw(ptr::null_mut()))?;
            if !remap.is_null() {
                return Ok(false);
            }
            let prior = part_deletes(sift_pg_base::pg::held(index.as_ptr()), self.old, granules)?;
            if prior.is_none() && link.src_dv_gen != 0 {
                return Ok(false);
            }
            let Some(deletes) = self.job.settled_deletes(granules)? else {
                return Ok(false);
            };
            let filter = if spec.predicate.is_null() {
                None
            } else {
                Some(RowFilter::open(heap, base, spec, stored.cast(), ptr::null())?)
            };
            let new = self.new_deletes(prior, deletes, granules, filter.as_ref(), build)?;
            filter.map_or(Ok(()), RowFilter::close)?;
            new.map_or(Ok(false), |(dead, rows)| self.take_out(&dead, deletes, rows, build))
        }
    }

    /// The rows that the summary counts and `deletes` have, and how many rows their granules have.
    /// Returns `None` if they cannot be taken out of the summary.
    unsafe fn new_deletes(
        &self,
        prior: Option<Deletes<'_>>,
        deletes: Deletes<'_>,
        granules: &[CSiftGranuleDesc],
        filter: Option<&RowFilter<'_>>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<Option<(Vec<FoldDeadRows>, u64)>, SiftError> {
        // SAFETY: the current context outlives the fold.
        let cx = unsafe { McxtRef::from_raw(ptr::null_mut()) };
        let (known, current) = (prior.map_or(&[][..], Deletes::dirty_granules), deletes.dirty_granules());
        let is_current = |old: &CDvGran| current.binary_search_by_key(&old.granule_id, |dead| dead.granule_id).is_ok();
        if !known.iter().all(is_current) {
            return Ok(None);
        }
        let (mut dead, mut read_rows) = (Vec::new(), 0);
        for granule in current.iter().map(|dead| dead.granule_id) {
            let desc = &granules[granule as usize];
            let prior_ptr = prior.map_or(ptr::null(), |dv| core::ptr::from_ref(dv.as_raw())).cast();
            // SAFETY: as above.
            let new = unsafe {
                sift_preagg_dv_granule_newly_dead(
                    prior_ptr,
                    granule,
                    core::ptr::from_ref(deletes.as_raw()).cast(),
                    granule,
                    desc.nrows,
                )
            };
            let Some((mut rows, mut count)) = new else {
                return Ok(None);
            };
            if count == 0 {
                continue;
            }
            if let Some(filter) = filter {
                // SAFETY: the filter is of the part.
                let Some(passing) = (unsafe { filter.retain(granule, desc, &mut rows[..count]) })? else {
                    return Ok(None);
                };
                count = passing;
            }
            if count > 0 {
                // SAFETY: the current context outlives the fold.
                dead.push(FoldDeadRows { granule, rows: unsafe { CountedArray::copy_in(cx, &rows[..count]) }? });
            }
            read_rows += u64::from(desc.nrows);
            build.scanned_bytes += u64::from(desc.data_len);
        }
        Ok(Some((dead, read_rows)))
    }

    /// Writes the summary without some rows, or links it once more if there are none.
    unsafe fn take_out(
        &self,
        dead: &[FoldDeadRows],
        deletes: Deletes<'_>,
        rows: u64,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<bool, SiftError> {
        let CubeJob { index, base, spec, part, part_id, .. } = *self.job;
        let mut record = self.job.record;
        if spec.granularity == SIFT_PREAGG_GLOBAL {
            record.link.flags = self.old.link.flags & SIFT_DERIVED_GLOBAL_MEMBER;
        }
        if dead.is_empty() {
            record.link.derived_gen = self.old.link.derived_gen;
            record.part = self.old.part;
            count_reused(part.ngranules);
            build.append(&record, true)?;
        } else {
            // SAFETY: the caller upholds the same contract, and the rows live as long as this call.
            unsafe {
                if GlobalDeletes::of(build).is_some_and(|kept| kept.parts.len() >= GlobalDeletes::MAX_PARTS) {
                    return Ok(false);
                }
                let dead = DeadPart {
                    desc: *part,
                    part_id,
                    granules: sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(dead)?.into_raw(),
                };
                let (index_rel, leaf, deltas) = (index.as_ptr(), spec.group_leaf, core::slice::from_ref(&dead));
                let left = guard(|| sift_preagg_dv_subtract_section(index_rel, base.rel, leaf, self.old, deltas))?;
                let Some(mut left) = left else {
                    return Ok(false);
                };
                left.push(PayloadSection::new(SiftSectionTag::SecDelvec, store_deletes(deletes.as_raw())?));
                left.write_source(index, self.shape(1), &mut record, build)?;
                build.append(&record, false)?;
                if record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER != 0 {
                    GlobalDeletes::keep(build, base.rel, &dead)?;
                }
            }
        }
        self.count_rows(rows, build);
        Ok(true)
    }

    fn shape(&self, ngranules: u32) -> PayloadShape {
        let (part, ncols) = (self.job.part, self.job.spec.plan.ncols);
        PayloadShape { level: u16::from(part.level), ncols, rows: part.nrows, ngranules, granule_rows: 0 }
    }

    fn count_rows(&self, read: u64, build: &mut SiftDerivedBuild<'_>) {
        build.base_rows_rescanned += read;
        #[cfg(feature = "testing")]
        // SAFETY: a counter of this backend.
        unsafe {
            crate::preagg::sift_preagg_refresh_stats.base_rows_rescanned += read as i64;
        }
        if self.job.part.nrows > read {
            build.count_carried_rows(self.job.part.nrows - read);
        }
    }
}
