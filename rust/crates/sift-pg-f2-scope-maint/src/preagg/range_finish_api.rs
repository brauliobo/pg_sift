//! Writes the summaries of a source from its staged ranges, and brings the summary of the whole index up to date.
use super::api::CPreaggMergePart;
use super::api::abi::{CDerivedBase, CPreaggIndexSpec};
use super::api::cd_stamp::sift_preagg_rollup_partials;
use super::api::contrib_tree::{contrib_tree_finish, mark_global_members};
use super::api::delta_merge::{global_subtract_ledger, sift_preagg_dv_subtract_section, sift_preagg_merge_inputs};
use super::api::engine_v2::sift_preagg_part_open;
use super::api::fold_changes::GlobalDeletes;
use super::api::merge::merge_global;
use super::f2c_phase_visit;
use super::payload::{Payload, PayloadSection, PayloadShape};
use crate::f2::consts::{
    SEC_PREAGG, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GLOBAL_GEN, SIFT_PREAGG_GLOBAL, SIFT_PSTREAM_MERGE_ONLY,
    SIFT_SEC_FLAG_INLINE,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS, SIFT_PREAGG_GRANULE,
    bms_add_member, host_alloc_array,
};
use crate::f2::preagg::pdl::preagg::sift_host_stat_add;
use crate::host::sift_f2_store_attr_leaves;
pub(crate) use crate::host::sift_meta_resolve_minor;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::shared::{CSecDirEntry, CSiftPart, SiftPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_preagg::contrib_tree::record_mergeable;
use sift_f2_preagg::global_finish::{GlobalStep, RootState, SiftGlobalTally, carried_by_partial_step, keep_root};
use sift_f2_preagg::merge_plan::plan_write_ranges;
use sift_f2_preagg::ops_abi_types::PreaggRange;
use sift_f2_preagg::quantile_walk::is_global_member;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
type OpenPart = *const sift_pg_col::host::types::CSiftPart;
/// Reads the bytes of a staged range.
pub(crate) type ReadRange<'r, 'a> = &'r dyn Fn(usize) -> Result<&'a [u8], SiftError>;
const F2C_PV_PREAGG_INDEX_FINISH: c_int = 57;
const F2C_PV_MARK_INPUTS: c_int = 58;
const FIRST_LOW_INVALID_HEAP_ATTR: c_int = -7;
pub(super) const GLOBAL_ROLLUP_INPUTS: c_int = 32;
unsafe extern "C" {
    fn bms_add_range(a: *mut sift_abi::PgBitmapset, lower: c_int, upper: c_int) -> *mut sift_abi::PgBitmapset;
}
/// Opens the section `data` of `range` as a merge input.
unsafe fn open_range(index: *mut HostRel, ncols: c_int, range: &PreaggRange, data: &[u8]) -> CPreaggMergePart {
    unsafe {
        let secdir = host_alloc_array::<CSecDirEntry>(1, true);
        (*secdir).tag = SEC_PREAGG;
        (*secdir).flags = SIFT_SEC_FLAG_INLINE;
        (*secdir).len = data.len() as u64;
        let part = host_alloc_array::<CSiftPart>(1, true);
        let mut parts: sift_pg_col::host::types::CSiftPartParts = sift_pg_base::zero::FromZeros::new_zeroed();
        parts.hdr.ncols = ncols as u16;
        parts.hdr.ngranules = range.ngranules;
        parts.hdr.nsec = 1;
        parts.secdir = secdir;
        parts.inline_payload = data.as_ptr().cast_mut().cast::<c_char>();
        parts.inline_len = data.len() as u32;
        if let Ok(p) = CSiftPart::from_parts(parts) {
            *part = p;
        }
        CPreaggMergePart::whole(index, sift_preagg_part_open(index, part), ptr::null())
    }
}
unsafe fn merge_ranges<'a>(
    index: &HostRel,
    spec: &CPreaggIndexSpec,
    ranges: &[PreaggRange],
    read: ReadRange<'_, '_>,
) -> Option<&'a [u8]> {
    let by_granule = spec.granularity == SIFT_PREAGG_GRANULE as i32
        || ranges.first().is_some_and(|r| r.flags & SIFT_DERIVED_PART_PARTIALS != 0);
    let (granules, granularity) = if by_granule {
        let granules = ranges.iter().map(|r| u64::from(r.ngranules)).sum();
        (granules, SIFT_PREAGG_GRANULE as i32)
    } else {
        (1, spec.granularity)
    };
    let flags = ranges.iter().fold(0, |flags, r| flags | r.format_flags);
    // SAFETY: the index is open, and the bytes of a range stay while it is merged.
    unsafe {
        let mut open = |at: usize| {
            open_range(
                index.as_ptr(),
                spec.plan.ncols,
                &ranges[at],
                crate::pg_result_val(index.as_ptr().cast::<sift_abi::HostRel>().as_ref(), || read(at)),
            )
        };
        sift_preagg_merge_inputs(&mut open, ranges.len() as c_int, granules, flags, granularity, None)
    }
}
/// Writes what `range` was made into, and appends its record. A range without a payload is only recorded.
fn write_range(
    index: &HostRel,
    part: &SiftPartDesc,
    spec: &CPreaggIndexSpec,
    range: PreaggRange,
    payload: Option<&Payload<'_>>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    let by_granule = spec.granularity == SIFT_PREAGG_GRANULE as i32;
    let has_partials =
        |payload: &Payload<'_>| payload.iter().any(|section| section.is(SiftSectionTag::SecPreaggRollup));
    let mut record = SiftDerivedRecord::default();
    record.link.src_gen = part.part_gen;
    record.link.flags = range.flags;
    record.part.ngranules = range.ngranules;
    record.granule = range.first;
    if let Some(payload) = payload {
        let gran_links = build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        if by_granule || (gran_links && (has_partials(payload) || part.ngranules == 1)) {
            record.link.flags |= SIFT_DERIVED_BATCH_DV;
        }
        let shape = PayloadShape {
            level: u16::from(part.level),
            ncols: spec.plan.ncols,
            rows: range.rows,
            ngranules: range.ngranules,
            granule_rows: range.granule_rows,
        };
        payload.write_source(index, shape, &mut record, build)?;
    }
    build.append(&record, false)
}
/// Writes the summary of `source` from its staged `ranges`.
///
/// # Safety
/// The index is open, the ranges are sections of `spec`, and the current context outlives the call.
pub(crate) unsafe fn sift_preagg_write_ranges(
    index: &HostRel,
    source: &SiftDerivedSourcePart,
    spec: &CPreaggIndexSpec,
    ranges: &[PreaggRange],
    read: ReadRange<'_, '_>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    let (part, granule_rows) = (&source.part, ranges[0].granule_rows);
    let plan = plan_write_ranges(spec.granularity as u8, build.ledger.header.link_mode, part.ngranules, ranges);
    let mut whole = PreaggRange {
        granule_rows,
        rows: part.nrows,
        ngranules: plan.whole_ngranules,
        flags: plan.whole_flags,
        ..PreaggRange::default()
    };
    let summary = |bytes| Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, bytes));
    let mut payload = None;
    if plan.should_merge {
        // SAFETY: the caller upholds the same contract.
        let merged = guard(|| unsafe { merge_ranges(&*index.as_ptr(), spec, ranges, read) })?;
        payload = merged.map(summary);
        if plan.part_partials
            && let Some(partials) = merged
        {
            let (level, ncols) = (u16::from(part.level), spec.plan.ncols);
            let shape = PayloadShape { level, ncols, rows: part.nrows, ngranules: part.ngranules, granule_rows };
            // SAFETY: as above. There are no dictionaries.
            let rolled =
                guard(|| unsafe { sift_preagg_rollup_partials(&*index.as_ptr(), ptr::null(), shape, partials) })?;
            payload = rolled.map(summary);
            match &mut payload {
                Some(payload) => payload.push(PayloadSection::new(SiftSectionTag::SecPreaggRollup, partials)),
                None => whole.flags &= !SIFT_DERIVED_PART_PARTIALS,
            }
        }
    }
    if payload.is_some() || spec.granularity != SIFT_PREAGG_GRANULE as i32 {
        return write_range(index, part, spec, whole, payload.as_ref(), build);
    }
    for (at, range) in ranges.iter().enumerate().filter(|(_, range)| range.len != 0) {
        write_range(index, part, spec, *range, Some(&summary(read(at)?)), build)?;
    }
    Ok(())
}
/// Collects the columns that the summaries of `spec` and its predicate read.
///
/// # Safety
/// The base has an open store, and the current context outlives the spec.
pub(crate) unsafe fn sift_preagg_spec_mark_inputs(spec: &mut CPreaggIndexSpec, base: &CDerivedBase) {
    f2c_phase_visit(F2C_PV_MARK_INPUTS);
    let plan = &spec.plan;
    // SAFETY: the caller upholds the same contract.
    unsafe {
        let store = &*base.store.cast::<super::api::abi::CF2Store>();
        let mut leaves = spec.input_leaves;
        for k in 0..plan.ncubes.max(0) as usize {
            let c = &plan.cube[k];
            for i in 0..usize::from(c.ndims) {
                let dl = c_int::from(c.dim_leaf[i]);
                if dl < plan.ncols {
                    leaves = bms_add_member(leaves, dl);
                }
            }
            for i in 0..usize::from(c.nmeasures) {
                leaves = bms_add_member(leaves, c_int::from(c.meas_leaf[i]));
            }
            for i in 0..usize::from(c.ndistinct) {
                leaves = bms_add_member(leaves, c_int::from(c.dist_leaf[i]));
            }
            for i in 0..usize::from(c.nsketches) {
                leaves = bms_add_member(leaves, c_int::from(plan.sketches[k][i].leaf));
            }
        }
        for bit in sift_pg_base::pg::ast::bms_iter(base.required.cast()) {
            let att = (bit + FIRST_LOW_INVALID_HEAP_ATTR) as usize;
            let first = c_int::from(*base.leaf.add(att));
            let attno = c_int::from(*store.leaf_attno.add(first as usize));
            let n = sift_f2_store_attr_leaves(base.store.cast(), attno);
            leaves = bms_add_range(leaves, first, first + n - 1);
        }
        for leaf in sift_pg_base::pg::ast::bms_iter(leaves.cast()) {
            let parent = c_int::from((*(*store.schema).cols.add(leaf as usize)).parent);
            if parent >= 0 {
                leaves = bms_add_member(leaves, parent);
            }
        }
        spec.input_leaves = leaves;
    }
}
pub unsafe extern "C" fn sift_preagg_index_finish(
    index: *mut HostRel,
    opaque: *const c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuild<'_>,
) {
    f2c_phase_visit(F2C_PV_PREAGG_INDEX_FINISH);
    // SAFETY: the caller passes an open index, its spec, its published ledger or null, and the build.
    unsafe {
        crate::pg_result(index, || {
            let spec = &*opaque.cast::<CPreaggIndexSpec>();
            if spec.lookup.decl.is_null() {
                finish_global(&*index, spec, previous.as_ref(), &mut *build)
            } else {
                crate::host::lookup_route_finish(&*index, previous.as_ref(), &mut *build)
            }
        });
    }
}
/// Brings the summaries of a preaggregate of the whole index up to the parts that a refresh has recorded.
unsafe fn finish_global(
    index: &HostRel,
    spec: &CPreaggIndexSpec,
    previous: Option<&SiftDerivedLedger>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    if spec.granularity != SIFT_PREAGG_GLOBAL || build.ledger.is_empty() {
        return Ok(());
    }
    // SAFETY: the caller upholds the same contract.
    unsafe {
        if build.partial_step {
            return previous.map_or(Ok(()), |previous| carry_global_nodes(previous, build));
        }
        let has_tree = guard(|| sift_meta_resolve_minor(index.as_ptr()))? >= SIFT_F2_FMT_2_4;
        if has_tree && contrib_tree_finish(index, spec, previous, build)? {
            return Ok(());
        }
        let root = GlobalRoot::follow(index, spec, previous, build)?;
        let is_written = root.link.derived_gen != 0;
        mark_global_members(build, is_written, false)?;
        if is_written { build.append(&root, false) } else { Ok(()) }
    }
}
/// Keeps the global summaries a partial step leaves valid.
unsafe fn carry_global_nodes(previous: &SiftDerivedLedger, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> {
    // SAFETY: the caller upholds the same contract.
    let deltas = unsafe { GlobalDeletes::of(build) }.map_or(0, |deletes| deletes.parts.count());
    let keep = keep_root(build.has_missing_prev, build.global_member_invalidated, build.repacked_global_delta, deltas);
    for at in previous.lower(SIFT_DERIVED_CONTRIB_GEN_BASE)?..previous.len() {
        let record = previous.record(at)?;
        if carried_by_partial_step(record.link.src_gen, record.link.flags, keep) {
            build.append(&record, true)?;
        }
    }
    Ok(())
}
/// The global summary of a refreshed index while it is brought up to its members.
struct GlobalRoot<'a, 'b> {
    index: &'a HostRel,
    spec: &'a CPreaggIndexSpec,
    build: &'a mut SiftDerivedBuild<'b>,
    old_members: c_int,
    tally: SiftGlobalTally,
    record: SiftDerivedRecord,
}
impl<'a, 'b> GlobalRoot<'a, 'b> {
    /// The record of the root that covers the refreshed ledger, without a payload when no member is left.
    unsafe fn follow(
        index: &'a HostRel,
        spec: &'a CPreaggIndexSpec,
        previous: Option<&SiftDerivedLedger>,
        build: &'a mut SiftDerivedBuild<'b>,
    ) -> Result<SiftDerivedRecord, SiftError> {
        let (mut prior, mut old_members) = (None, 0);
        if let Some(previous) = previous {
            prior = previous.find(SIFT_DERIVED_GLOBAL_GEN)?.map(|(_, record)| record);
            for at in 0..previous.len() {
                old_members += c_int::from(is_global_member(previous.record(at)?.link.flags));
            }
        }
        let mut tally = SiftGlobalTally::default();
        for at in 0..build.ledger.len() {
            let record = build.ledger.record(at)?;
            if record_mergeable(record.link.derived_gen, record.link.flags) {
                tally.add(record.part.nrows, record.part.nbytes, is_global_member(record.link.flags));
            }
        }
        // SAFETY: the caller upholds the same contract.
        let deltas = unsafe { GlobalDeletes::of(build) };
        let state = RootState {
            incremental: tally.incremental(old_members, build.repacked_global_delta, prior.is_some()),
            has_prior: prior.is_some(),
            merge_only: spec.stream_caps.summary_flags & SIFT_PSTREAM_MERGE_ONLY != 0,
            old_members,
            deltas: deltas.map_or(0, |deletes| deletes.parts.count()),
        };
        let mut root = Self { index, spec, build, old_members, tally, record: SiftDerivedRecord::default() };
        root.record.link.src_gen = SIFT_DERIVED_GLOBAL_GEN;
        // SAFETY: as above.
        let kept = unsafe {
            match (tally.step(state), &prior, previous, deltas) {
                (GlobalStep::Drop, ..) => return Ok(root.record),
                (GlobalStep::Reuse, Some(prior), ..) => return Ok(*prior),
                (GlobalStep::SubtractMembers, Some(prior), Some(previous), _) => {
                    root.subtract_members(prior, previous)?.map(|adjusted| (prior, adjusted))
                }
                (GlobalStep::SubtractRows, Some(prior), _, Some(deltas)) => {
                    root.subtract_rows(prior, deltas)?.map(|adjusted| (prior, adjusted))
                }
                _ => prior.as_ref().filter(|_| state.incremental).map(|prior| (prior, ptr::null())),
            }
        };
        if root.record.link.derived_gen == 0 {
            // SAFETY: as above.
            unsafe { root.merge(kept) }?;
        }
        Ok(root.record)
    }
    /// Keeps `payload` as the root when no member is missing in it, else as an input of the merge.
    unsafe fn keep(&mut self, payload: &Payload<'_>, rows: u64) -> Result<OpenPart, SiftError> {
        let shape = PayloadShape { level: 1, ncols: self.spec.plan.ncols, rows, ngranules: 1, granule_rows: 0 };
        if self.tally.added == 0 {
            payload.write(self.index, shape, &mut self.record, &mut self.build.guard)?;
            return Ok(ptr::null());
        }
        let (part, desc) = payload.in_memory(self.index, shape)?;
        self.tally.largest = self.tally.largest.max(desc.nbytes);
        Ok(part)
    }
    /// Takes the members that left out of the published root; `None` when that is not possible.
    unsafe fn subtract_members(
        &mut self,
        prior: &SiftDerivedRecord,
        previous: &SiftDerivedLedger,
    ) -> Result<Option<OpenPart>, SiftError> {
        let retired = self.old_members - self.tally.retained;
        // SAFETY: the caller upholds the same contract.
        unsafe {
            let left = global_subtract_ledger(self.index, previous, &self.build.ledger, prior, retired as usize)?;
            left.map(|payload| self.keep(&payload, self.tally.total_nrows)).transpose()
        }
    }
    /// Takes newly deleted rows out of the published root; `None` when that is not possible.
    unsafe fn subtract_rows(
        &mut self,
        prior: &SiftDerivedRecord,
        deletes: &GlobalDeletes,
    ) -> Result<Option<OpenPart>, SiftError> {
        let rows = if self.tally.added == 0 { self.tally.total_nrows } else { prior.part.nrows };
        // SAFETY: the caller upholds the same contract.
        unsafe {
            let (index, leaf) = (self.index.as_ptr(), self.spec.group_leaf);
            let left = guard(|| sift_preagg_dv_subtract_section(index, deletes.base, leaf, prior, &deletes.parts))?;
            left.map(|payload| self.keep(&payload, rows)).transpose()
        }
    }
    /// Merges the members the root lacks: into what `kept` leaves of the published root, else all of them.
    unsafe fn merge(&mut self, kept: Option<(&SiftDerivedRecord, OpenPart)>) -> Result<(), SiftError> {
        let inputs = self.tally.merge_inputs(kept.is_some());
        let largest = self.tally.largest.max(kept.map_or(0, |(prior, _)| prior.part.nbytes));
        let (index, spec, count) = (self.index, self.spec, inputs.max(0) as usize);
        // SAFETY: the caller upholds the same contract.
        let merged = unsafe { merge_global(index, spec, self.build, kept, count, largest, &mut self.record) }?;
        if merged {
            sift_host_stat_add(GLOBAL_ROLLUP_INPUTS, i64::from(inputs));
            #[cfg(feature = "testing")]
            // SAFETY: a counter of this backend.
            unsafe {
                super::sift_preagg_refresh_stats.contrib_children_merged += i64::from(inputs);
            }
        }
        Ok(())
    }
}
