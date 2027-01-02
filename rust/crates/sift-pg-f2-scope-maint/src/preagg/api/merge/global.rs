//! Merges the summaries of all parts into the one of the whole index, in passes that keep to the memory budget.
use super::inputs::{MergeInputs, section_granules};
use crate::f2::consts::{F2C_PV_STREAM_READ_RUN, SIFT_DERIVED_BATCH_DV};
use crate::f2::preagg::common::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_PREAGG_PART, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, f2c_phase_visit,
};
use crate::f2::preagg::pdl::preagg::{sift_host_preagg_check_interrupts, sift_host_preagg_mem_commit};
use crate::host::{sift_part_decoded_size, sift_part_section};
use crate::preagg::api::CPreaggMergePart;
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedRecord};
use crate::preagg::payload::{Payload, PayloadSection, PayloadShape, open_payload};
use crate::shared::CPreaggPart;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BLCKSZ;
use sift_f2_preagg::contrib_tree::record_mergeable;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_core::sys::runtime::spool::RecordSpool;

/// The most summaries that are merged at once.
const MAX_FAN: u64 = 16;

/// Summaries that wait for the next pass: the rows, the length of the summary and of the dictionaries, and both.
type Runs = RecordSpool<u8>;

struct GlobalMerge<'a> {
    index: &'a HostRel,
    spec: &'a CPreaggIndexSpec,
    /// What is left of the published summary, and its part if it was changed.
    kept: Option<(&'a SiftDerivedRecord, *const CSiftPart)>,
    next_record: usize,
}

/// One pass over all inputs.
#[derive(Clone, Copy)]
struct GlobalPass {
    from: Option<Runs>,
    /// Where the merged summaries go. Without it, there is one, which is written to the index.
    to: Option<Runs>,
    count: usize,
    fan: usize,
    /// What an input takes at most, unless it has to be decompressed.
    input_bytes: u64,
    limit: u64,
}

/// Writes the summary of `count` inputs: of `kept`, and of the members of the ledger that it lacks. Returns `false`
/// if the budget is too small.
///
/// # Safety
/// The index is open, `build` is a refresh of it, and `kept` is in the current context.
pub(crate) unsafe fn merge_global(
    index: &HostRel,
    spec: &CPreaggIndexSpec,
    build: &mut SiftDerivedBuild<'_>,
    kept: Option<(&SiftDerivedRecord, *const CSiftPart)>,
    mut count: usize,
    mut largest: u64,
    record: &mut SiftDerivedRecord,
) -> Result<bool, SiftError> {
    // SAFETY: the current context outlives this call.
    let outer = unsafe { McxtRef::from_raw(ptr::null_mut()) };
    let mut batch = PgMemCtx::growing(outer, c"sift global merge inputs")?;
    let mut merge = GlobalMerge { index, spec, kept, next_record: 0 };
    let fixed = (32 + size_of::<CPreaggMergePart>() + size_of::<CPreaggPart>() + 256) as u64
        + spec.plan.ncols as u64 * size_of::<*const u32>() as u64;
    let mut from: Option<Runs> = None;
    loop {
        let limit = build.budget / 8;
        let input_bytes = fixed + largest.max(2 * BLCKSZ as u64) + from.map_or(0, |_| largest);
        let fan = MAX_FAN.min(limit / input_bytes) as usize;
        if fan < count.clamp(1, 2) {
            close(from)?;
            return Ok(false);
        }
        // SAFETY: the current context outlives the passes.
        let to = if count > fan { Some(Runs::begin((build.budget / 16) as usize)?) } else { None };
        // SAFETY: the caller upholds the same contract.
        let longest = merge.run(GlobalPass { from, to, count, fan, input_bytes, limit }, &mut batch, record, build)?;
        close(from)?;
        let (Some(longest), Some(runs)) = (longest, to) else {
            close(to)?;
            return Ok(longest.is_some());
        };
        runs.rewind()?;
        (from, largest, count) = (to, longest, count.div_ceil(fan));
    }
}

crate::scope::store::pg::pg_safe_fns! {
    close(runs: Option<Runs>) -> Result<(), SiftError> => {
// SAFETY: the merge owns its spools, and is done with this one.
    Ok(runs.map_or(Ok(()), |runs| guard(|| { runs.close() }))?)
    };
}

impl GlobalMerge<'_> {
    /// Merges the inputs of a pass, some at a time. Returns the size of the largest result, or `None` if some inputs
    /// take more than the budget.
    fn run(
        &mut self,
        pass: GlobalPass,
        batch: &mut PgMemCtx<'_>,
        record: &mut SiftDerivedRecord,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<Option<u64>, SiftError> {
        let written = || pass.to.map_or(0, Runs::count);
        let mut longest = 0;
        for first in (0..pass.count).step_by(pass.fan) {
            let (before, cx) = (written(), batch.mcxt());
            // SAFETY: the guard takes the errors that PostgreSQL raises, before they leave the context.
            let merged = cx.switch(|| guard(|| self.merge_some(&pass, first, cx, record, build)))??;
            batch.reset()?;
            if !merged {
                return Ok(None);
            }
            longest = longest.max(written() - before);
        }
        Ok(Some(longest as u64))
    }

    crate::scope::store::pg::pg_safe_methods! {
            /// Merges the inputs from the one at `first` on. A guard catches the errors that PostgreSQL raises.
            merge_some(&mut self, pass: &GlobalPass, first: usize, cx: McxtRef<'_>, record: &mut SiftDerivedRecord, build: &mut SiftDerivedBuild<'_>,) -> Result<bool, SiftError> => {
    let (index, ncols) = (self.index, self.spec.plan.ncols);
            let parts = cx.alloc_zeroed_slice::<*const CSiftPart>(pass.fan.min(pass.count - first))?;
            let (mut charge, mut rows) = (parts.len() as u64 * pass.input_bytes, 0);
            sift_host_preagg_check_interrupts();
            sift_host_preagg_mem_commit(cx.as_ptr().cast(), charge);
            // SAFETY: the caller upholds the same contract.
            {
                for (at, part) in parts.iter_mut().enumerate() {
                    let (opened, nrows) = match pass.from {
                        Some(runs) => read_run(index, runs, ncols, cx)?,
                        None => self.input(first + at, build)?,
                    };
                    (*part, rows) = (opened, rows + nrows);
                    let section = sift_part_section(opened, SiftSectionTag::SecPreagg as u16).as_ref();
                    let packed = SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED;
                    if let Some(section) = section.filter(|section| section.flags & packed != 0) {
                        charge += sift_part_decoded_size(index, &*opened.cast(), section);
                        if charge > pass.limit {
                            return Ok(false);
                        }
                    }
                }
                sift_host_preagg_mem_commit(cx.as_ptr().cast(), charge);
                let mut inputs = MergeInputs::of_open(cx, index, self.spec, parts)?;
                if !inputs.unite_dicts()? {
                    return Ok(false);
                }
                let merged = inputs.merge_sections(|_| SiftSectionTag::SecPreagg, SIFT_PREAGG_PART as u8, None)?;
                let Some(summary) = merged else {
                    return Ok(false);
                };
                let mut payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, summary));
                inputs.push_dicts(&mut payload)?;
                if let Some(runs) = pass.to {
                    write_run(runs, rows, &payload)?;
                    return Ok(true);
                }
                if build.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
                    record.link.flags |= SIFT_DERIVED_BATCH_DV;
                }
                let ngranules = section_granules(summary);
                let shape = PayloadShape { level: 1, ncols, rows, ngranules, granule_rows: 0 };
                payload.write(index, shape, record, &mut build.guard)?;
            }
            Ok(true)
            };
        }

    /// Opens the input at `at`, and returns also its rows: first what is kept, then the members of the ledger.
    fn input(&mut self, at: usize, build: &SiftDerivedBuild<'_>) -> Result<(*const CSiftPart, u64), SiftError> {
        if let Some((prior, adjusted)) = self.kept.filter(|_| at == 0) {
            // SAFETY: the record is one of the index.
            let part = if adjusted.is_null() { open_payload(self.index, &prior.part)? } else { adjusted };
            return Ok((part, prior.part.nrows));
        }
        loop {
            let record = build.ledger.record(self.next_record)?;
            self.next_record += 1;
            let is_in_kept = self.kept.is_some() && record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER != 0;
            if record_mergeable(record.link.derived_gen, record.link.flags) && !is_in_kept {
                // SAFETY: as above.
                return Ok((open_payload(self.index, &record.part)?, record.part.nrows));
            }
        }
    }
}

fn write_run(runs: Runs, rows: u64, payload: &Payload<'_>) -> Result<(), SiftError> {
    let mut sections = payload.iter().filter_map(|section| section.bytes());
    let (summary, dicts) = (sections.next().unwrap_or_default(), sections.next().unwrap_or_default());
    for word in [rows, summary.len() as u64, dicts.len() as u64] {
        runs.extend(&word.to_ne_bytes())?;
    }
    runs.extend(summary)?;
    runs.extend(dicts)
}

/// Opens the next summary of a spool, and returns also its rows.
fn read_run(
    index: &HostRel,
    runs: Runs,
    ncols: core::ffi::c_int,
    cx: McxtRef<'_>,
) -> Result<(*const CSiftPart, u64), SiftError> {
    f2c_phase_visit(F2C_PV_STREAM_READ_RUN);
    let mut header = [[0; 8]; 3];
    header.iter_mut().try_for_each(|word| runs.read_into(word))?;
    let [rows, summary, dicts] = header.map(u64::from_ne_bytes);
    let read = |len: u64| -> Result<&[u8], SiftError> {
        let bytes = cx.alloc_zeroed_slice(len as usize)?;
        runs.read_into(bytes)?;
        Ok(bytes)
    };
    let mut payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, read(summary)?));
    if dicts != 0 {
        payload.push(PayloadSection::new(SiftSectionTag::SecDicts, read(dicts)?));
    }
    let shape = PayloadShape { level: 1, ncols, rows, ngranules: 1, granule_rows: 0 };
    Ok((payload.in_memory(index, shape)?.0, rows))
}
