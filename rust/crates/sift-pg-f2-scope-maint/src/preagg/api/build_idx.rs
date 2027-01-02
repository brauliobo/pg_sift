use super::super::distinct::SiftDictEnc;
use super::super::payload::{Payload, PayloadSection, PayloadShape};
use super::abi::{CDerivedBase, CPreaggIndexSpec, CPreaggPartInput};
use super::build_cube::{CubeJob, build_cubes, count_reused};
use super::cd_stamp::stamp_section;
use super::fold_changes::ChangeFold;
use crate::f2::consts::{SIFT_DERIVED_BATCH_DV, SIFT_PREAGG_GLOBAL};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS,
    SIFT_DERIVED_SRC_PATCHED, SIFT_DERIVED_UNSETTLED_DV, SIFT_PREAGG_GRANULE,
};
use crate::f2::preagg::pdl::preagg::{store_deletes, store_granule_deletes};
use crate::preagg::api::am::sift_preagg_index_source_current;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::derived::io_read::unsettled_carry_ok;
use crate::shared::{CDv, CDvGran, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::handles::SiftDerivedBase;
use sift_f2_preagg::cd_stamp::CdDigest;
use sift_f2_preagg::merge_plan::{ComputeWriteCubePlanArgs, compute_write_cube_plan};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
/// What the summaries of a source are made from.
#[derive(Clone, Copy)]
pub(super) struct CubeSource<'a> {
    pub index: &'a HostRel,
    pub spec: &'a CPreaggIndexSpec,
    pub part: &'a SiftPartDesc,
    pub granules: &'a [CSiftGranuleDesc],
    pub input: &'a CPreaggPartInput,
    pub dicts: *const *const SiftDictEnc,
}
/// The sections that some granules of a source were made into.
#[derive(Clone, Copy, Default)]
pub(super) struct CubeSections<'a> {
    pub summary: Option<PayloadSection<'a>>,
    pub partials: Option<PayloadSection<'a>>,
    pub raw: Option<PayloadSection<'a>>,
    pub digests: Option<&'a [CdDigest]>,
    pub cube_elems: Option<&'a [u64; SIFT_PREAGG_MAX_CUBES]>,
    pub member_rows: u64,
}
impl CubeSource<'_> {
    /// Writes the summaries of `ngranules` granules from the one of `record` on, and appends the record.
    ///
    /// # Safety
    /// The sections are of this source, its deletes and dictionaries are open, and the current context outlives
    /// the call.
    pub(super) fn write(
        &self,
        made: &CubeSections<'_>,
        mut record: SiftDerivedRecord,
        ngranules: u32,
        rows: u64,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        unsafe {
            let (spec, input, first) = (self.spec, self.input, record.granule);
            let has_lookup = !spec.lookup.decl.is_null();
            let summary_tag = if has_lookup { SiftSectionTag::SecDerivedList } else { SiftSectionTag::SecPreagg };
            let plan = compute_write_cube_plan(ComputeWriteCubePlanArgs {
                granularity: spec.granularity as u8,
                link_mode: build.ledger.header.link_mode,
                sec_tag: summary_tag as u16,
                has_sec_data: made.summary.is_some(),
                partials_tag: made.partials.map_or(0, |partials| partials.tag()),
                has_partials_data: made.partials.is_some(),
                has_dict_leaves: !spec.dict_leaves.is_null(),
                has_local_dicts: !input.local_dicts.is_null(),
                has_remap: !input.remap.is_null(),
                has_dv: !input.dv.is_null(),
                has_lookup,
                record_granule: first,
                record_flags: record.link.flags,
                ng: ngranules,
                desc_ngranules: self.part.ngranules,
            });
            record.part.ngranules = plan.out_ngranules;
            let Some(summary) = made.summary else {
                return build.append(&record, false);
            };
            record.link.flags |= plan.extra_flags;
            let (mut ndead, mut payload) = (0, Payload::new(summary));
            made.partials.into_iter().chain(made.raw).for_each(|section| payload.push(section));
            let granules = first..first + ngranules;
            let deletes = input.dv.as_ref().map(|dv| sift_pg_f2_storage::storage::abi::Deletes::from_ref(dv));
            let stamps = stamp_section(self.index, made.digests, deletes, self.part, granules.clone())?;
            if let Some((stamps, has_changes)) = stamps {
                payload.push(stamps);
                record.link.flags |= if has_changes { SIFT_DERIVED_BATCH_CD } else { 0 };
            }
            if plan.need_dict_sec {
                let compress_alg = (*(*input.base).store).spec.compress_alg;
                payload.push_dicts(self.dicts, spec.plan.ncols, compress_alg)?;
            }
            let deletes = input.dv.as_ref().filter(|_| plan.need_dv_sec);
            if let Some(deletes) = deletes {
                let stored = if plan.batch_dv {
                    let of_part = opt_slice(deletes.gran, deletes.ndirty as usize).iter();
                    let within = of_part.filter(|dead| granules.contains(&dead.granule_id) && dead.ndead > 0);
                    let mut dead: Vec<_> =
                        within.map(|dead| CDvGran { granule_id: dead.granule_id - first, ..*dead }).collect();
                    ndead = dead.iter().map(|dead| dead.ndead as u64).sum();
                    let (gran, ndirty) = (dead.as_mut_ptr(), dead.len() as c_int);
                    let batch = CDv { ngranules, ndirty, gran, ..*deletes };
                    let at = &self.granules[first as usize..];
                    (ndirty > 0).then(|| store_granule_deletes(&batch, at)).transpose()?
                } else {
                    Some(store_deletes(deletes)?)
                };
                if let Some(stored) = stored {
                    payload.push(PayloadSection::new(SiftSectionTag::SecDelvec, stored));
                }
            }
            self.push_family(&mut payload, made, record.link.flags, granules)?;

            let shape = PayloadShape {
                level: u16::from(self.part.level),
                ncols: spec.plan.ncols,
                rows,
                ngranules: plan.out_ngranules,
                granule_rows: { (*input.part).hdr().granule_rows },
            };
            payload.write_source(self.index, shape, &mut record, build)?;
            if record.link.flags & (SIFT_DERIVED_BATCH_DV | SIFT_DERIVED_UNSETTLED_DV) == SIFT_DERIVED_BATCH_DV {
                record.part.ndead = ndead;
            }
            build.append(&record, false)
        }
    }
}
pub unsafe extern "C" fn sift_preagg_index_part(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *const SiftDerivedBase,
    opaque: *const c_void,
    source: *const SiftDerivedSourcePart,
    build: *mut SiftDerivedBuild<'_>,
) {
    // SAFETY: the refresh passes what it has open.
    unsafe {
        let (base, spec) = (&*base.cast::<CDerivedBase>(), &*opaque.cast::<CPreaggIndexSpec>());
        crate::pg_result(index, || {
            let (job, build) = (CubeJob::new(heap, &*index, base, spec, &*source), &mut *build);
            index_source(&job, (*source).patched, build)
        });
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Makes the summaries of a source: links the stored ones, folds its changes into them, or reads it again.
    /// A refresh that stopped in the source goes on from there.
    ///
    /// # Safety
    /// The relations of the job are open, the job is all of the source, and `build` is a refresh of its index.
    pub(crate) index_source(job: &CubeJob<'_>, patched: bool, build: &mut SiftDerivedBuild<'_>,) -> Result<(), SiftError> => {
let &CubeJob { heap, index, base, spec, part, record, .. } = job;
    let previous = build.previous;
    let old = previous.map(|ledger| ledger.find(part.part_gen)).transpose()?.flatten();
    let (by_granule, unsettled) =
        (spec.granularity == SIFT_PREAGG_GRANULE as i32, record.link.flags & SIFT_DERIVED_UNSETTLED_DV != 0);
    let granule_links = by_granule || build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
    let resumed = core::mem::take(&mut build.resume_granule);
    let first = if granule_links && resumed < part.ngranules { resumed } else { 0 };
    if patched && base.rel == heap && spec.granularity == SIFT_PREAGG_GLOBAL {
        let mut record = record;
        record.link.flags |= SIFT_DERIVED_SRC_PATCHED;
        return build.append(&record, false);
    }
    if let (0, Some(ledger), Some((at, old))) = (first, previous, &old) {
        let carries = unsettled && !patched && unsettled_carry_ok(ledger, part.part_gen, granule_links)?;
        // SAFETY: as above.
        let is_current = |verdict: *mut sift_abi::handles::SiftJournalVerdict| {
            sift_preagg_index_source_current(
                index,
                Some(unsafe { &*ptr::from_ref(base).cast() }),
                old,
                unsafe { verdict.as_mut() },
            )
        };
        if carries && guard(|| is_current(ledger.verdict.cast()))? {
            return link_unsettled(job, ledger, *at, granule_links, build);
        }
        let has = |flag| old.link.flags & flag != 0;
        let sliced = old.is_slice() || (granule_links && old.granule_span() != part.ngranules);
        let has_partials = has(SIFT_DERIVED_PART_PARTIALS);
        let folds = if patched { part.ngranules == 1 || has_partials } else { !has_partials };
        let has_lookup = !spec.lookup.decl.is_null();
        if folds && !by_granule && !has_lookup && !has(SIFT_DERIVED_BATCH_CD) && !sliced {
            let fold = ChangeFold { job, old };
            // SAFETY: as above.
            if if patched { fold.columns(build) } else { fold.deletes(build) }? {
                return Ok(());
            }
        }
    }
    // SAFETY: as above.
    build_cubes(&job.only(first..part.ngranules), build)
    };
}

/// Appends the stored records of a source again, whose new deletes are not settled yet.
fn link_unsettled(
    job: &CubeJob<'_>,
    ledger: &SiftDerivedLedger,
    mut at: usize,
    granule_links: bool,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    let part = job.part;
    while let Some(mut record) = ledger.next_of(part.part_gen, &mut at)? {
        record.link.src_dv_gen = job.record.link.src_dv_gen;
        record.link.src_ndead = 0;
        record.link.flags = SIFT_DERIVED_UNSETTLED_DV | (record.link.flags & !SIFT_DERIVED_GLOBAL_MEMBER);
        build.append(&record, true)?;
        if !granule_links {
            break;
        }
    }
    build.count_carried_rows(part.nrows);
    count_reused(part.ngranules);
    Ok(())
}
