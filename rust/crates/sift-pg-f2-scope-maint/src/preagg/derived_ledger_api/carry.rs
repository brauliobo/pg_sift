//! What a refresh keeps of the sources that it does not build anew, and how it ends those that it does.
use super::retain::derived_retain_superseded;
use crate::f2::consts::{F2C_PV_DER_COPY_GRAN_PREFIX, F2C_PV_SOURCE_RECORD};
use crate::f2::preagg::common::{SIFT_DERIVED_GLOBAL_MEMBER, f2c_phase_visit};
use crate::f2::preagg::derived_run::sift_host_derived_ops_reuse_check;
#[cfg(feature = "testing")]
use crate::f2::preagg::sift_preagg_refresh_stats;
use crate::preagg::derived::abi::{
    SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use sift_abi::HostRel;
use sift_f2_derived::host_io::ledger_queries::{ComputeFinishSourceArgs, compute_finish_source};
use sift_f2_derived::parallel::PartDisp;
use sift_f2_derived::record::is_synthetic_gen;
use sift_f2_preagg::merge_plan::SIFT_DERIVED_UNSETTLED_DV;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_core::sys::runtime::spool::RecordSpool;

/// The first record that `ledger` has of `pgen`, looked for from `at` on. It notes in `missing` a source on the way
/// that is not `last_gen`, the last one found.
pub(crate) fn source_record(
    ledger: &SiftDerivedLedger,
    pgen: u64,
    at: &mut usize,
    last_gen: &mut u64,
    missing: &mut bool,
) -> Result<Option<SiftDerivedRecord>, SiftError> {
    f2c_phase_visit(F2C_PV_SOURCE_RECORD);
    while *at < ledger.len() {
        let record = ledger.record(*at)?;
        let src_gen = record.link.src_gen;
        if src_gen == pgen {
            *last_gen = pgen;
            return Ok(Some(record));
        }
        if src_gen > pgen {
            break;
        }
        *missing |= !is_synthetic_gen(src_gen) && src_gen != *last_gen;
        *at += 1;
    }
    Ok(None)
}

pub(crate) fn is_global_member(record: Option<&SiftDerivedRecord>) -> bool {
    record.is_some_and(|record| record.link.flags & SIFT_DERIVED_GLOBAL_MEMBER != 0)
}

/// The counts of a build when it starts with a source.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SourceStart {
    bytes: u64,
    scanned: u64,
    rescanned: u64,
    reported: u64,
}

impl SourceStart {
    pub(crate) const fn of(build: &SiftDerivedBuild<'_>) -> Self {
        Self {
            bytes: build.ledger.header.total_derived_bytes,
            scanned: build.scanned_bytes,
            rescanned: build.base_rows_rescanned,
            reported: build.progress_rows,
        }
    }

    pub(crate) fn report_rows(self, build: &mut SiftDerivedBuild<'_>) {
        build.report_rows_since(self.rescanned, self.reported);
    }
}

/// Where a refresh is after a source that it built.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SourceEnd {
    pub(crate) cursor: SiftDerivedResumeCursor,
    pub(crate) yielded: bool,
    pub(crate) more: bool,
}

/// The sources of one refresh.
#[derive(Debug)]
pub(crate) struct SourceRefresh<'a> {
    pub(crate) previous: Option<&'a SiftDerivedLedger>,
    pub(crate) preagg: bool,
    pub(crate) by_granule: bool,
    /// Whether a later step can make the summaries of a source from those of the sources that it replaces.
    pub(crate) merges: bool,
    pub(crate) pending: Option<RecordSpool<SiftDerivedSourcePart>>,
}

impl SourceRefresh<'_> {
    /// Keeps the summaries of a source that this refresh does not build, or notes that the source has none yet.
    /// `at` is where its records are, when that is known. It then moves behind them.
    pub(crate) fn carry(
        &mut self,
        disp: PartDisp,
        source: &SiftDerivedSourcePart,
        old: Option<&SiftDerivedRecord>,
        at: Option<&mut usize>,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let (Some(previous), part) = (self.previous, &source.part) else { return Ok(()) };
        match disp {
            PartDisp::UnsettledCarry => {
                build.global_member_invalidated |= is_global_member(old);
                let mut at = previous.lower(part.part_gen)?;
                while let Some(mut kept) = previous.next_of(part.part_gen, &mut at)? {
                    kept.link.src_dv_gen = part.dv_gen;
                    kept.link.src_ndead = 0;
                    kept.link.flags = SIFT_DERIVED_UNSETTLED_DV | (kept.link.flags & !SIFT_DERIVED_GLOBAL_MEMBER);
                    build.append(&kept, true)?;
                    if !self.by_granule {
                        break;
                    }
                }
                build.count_carried_rows(part.nrows);
                note_reused_source(build, part.ngranules, true);
            }
            PartDisp::CleanCarry | PartDisp::DeferredCarry => {
                if disp == PartDisp::CleanCarry {
                    note_reused_source(build, part.ngranules, self.preagg);
                }
                match at {
                    Some(at) => build.carry_records(previous, source, at)?,
                    None => build.carry_records(previous, source, &mut previous.lower(part.part_gen)?)?,
                }
            }
            PartDisp::DeferredPending if self.merges && !previous.is_empty() => {
                let pending = match self.pending {
                    Some(pending) => pending,
                    // SAFETY: the current context is the one of the refresh, which ends the spool in `end`.
                    None => *self.pending.insert(unsafe { RecordSpool::begin((build.budget / 16) as usize)? }),
                };
                pending.push(source)?;
            }
            PartDisp::DeferredPending | PartDisp::Lineage | PartDisp::Rebuild => {}
        }
        Ok(())
    }

    /// Keeps the first `limit` granules of a source, whose build goes on behind them. Returns `None` when the refresh
    /// before did not have them all, and otherwise whether some are out of date.
    ///
    /// # Safety
    /// `index` is open and has the operations `ops`.
    pub(crate) unsafe fn carry_prefix(
        &self,
        index: *mut HostRel,
        ops: &crate::preagg::api::abi::CDerivedOps,
        source: &SiftDerivedSourcePart,
        limit: u32,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<Option<bool>, SiftError> {
        f2c_phase_visit(F2C_PV_DER_COPY_GRAN_PREFIX);
        let (Some(previous), src_gen) = (self.previous, source.part.part_gen) else { return Ok(None) };
        let first = previous.lower(src_gen)?;
        let (mut at, mut covered) = (first, 0);
        while covered != limit {
            let Some(mut record) = previous.next_of(src_gen, &mut at)? else { return Ok(None) };
            let end = record.granule + record.granule_span();
            if record.granule != covered || (end > limit && !record.cut(covered, limit - covered, false)) {
                return Ok(None);
            }
            covered = end.min(limit);
        }
        let mut stale = false;
        (at, covered) = (first, 0);
        while covered != limit {
            let Some(mut record) = previous.next_of(src_gen, &mut at)? else { break };
            let end = record.granule + record.granule_span();
            if end > limit {
                let _ = record.cut(covered, limit - covered, true);
            }
            let record = &record;
            // SAFETY: the caller upholds the same contract.
            stale |=
                !guard(|| unsafe { sift_host_derived_ops_reuse_check(ops, index, source, record, previous.verdict) })?;
            build.append(record, true)?;
            covered = end.min(limit);
        }
        Ok(Some(stale))
    }

    /// Counts a source that was built, or `merged` from the summaries of the sources that it replaces.
    pub(crate) fn finish(
        &self,
        source: &SiftDerivedSourcePart,
        old: Option<&SiftDerivedRecord>,
        start: SourceStart,
        merged: bool,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<SourceEnd, SiftError> {
        let (part, ledger) = (&source.part, &build.ledger.header);
        let out = compute_finish_source(ComputeFinishSourceArgs {
            is_preagg: self.preagg,
            link_mode: ledger.link_mode,
            src_gen: part.part_gen,
            src_nbytes: part.nbytes,
            src_ngranules: part.ngranules,
            has_old: old.is_some(),
            delta_bytes: ledger.total_derived_bytes - start.bytes,
            delta_written: core::mem::take(&mut build.source_written_bytes),
            before_scanned: start.scanned,
            cur_scanned: build.scanned_bytes,
            merged,
            build_yielded: build.yielded,
            yield_granule: build.yield_granule,
            budget_hit: !build.yielded && build.budget_hit(),
        });
        #[cfg(feature = "testing")]
        // SAFETY: counters of this backend.
        unsafe {
            sift_preagg_refresh_stats.summary_only_compaction_merges += out.preagg_stat_merges as i64;
            sift_preagg_refresh_stats.summary_granules_reused += out.preagg_stat_granules as i64;
        }
        build.scanned_bytes += out.add_scanned_bytes;
        if out.inc_reused_batches {
            build.reused_batches += 1;
        } else {
            build.rebuilt_batches += 1;
            build.written_bytes += out.add_written_bytes;
        }
        if let Some(previous) = self.previous.filter(|_| out.copy_suffix) {
            build.carry_granules_from(previous, part.part_gen, build.yield_granule)?;
        }
        if core::mem::take(&mut build.yielded) {
            build.yield_granule = 0;
        }
        let cursor =
            SiftDerivedResumeCursor { src_gen: out.next_cursor_gen, granule: out.next_cursor_granule, flags: 0 };
        Ok(SourceEnd { cursor, yielded: out.set_yielded, more: out.set_more })
    }

    /// Keeps the summaries that the sources still to be made need, unless the refresh gives up.
    ///
    /// # Safety
    /// `base_rel` is open, and the sources are parts of it.
    pub(crate) unsafe fn end(
        self,
        base_rel: *mut HostRel,
        gives_up: bool,
        build: &mut SiftDerivedBuild<'_>,
    ) -> Result<(), SiftError> {
        let Some(pending) = self.pending else { return Ok(()) };
        // SAFETY: the caller upholds the same contract, and the spool ends here.
        unsafe {
            if let Some(previous) = self.previous.filter(|_| !gives_up) {
                derived_retain_superseded(base_rel, previous, build, pending)?;
            }
            pending.close();
        }
        Ok(())
    }
}

#[cfg_attr(not(feature = "testing"), expect(unused_variables))]
fn note_reused_source(build: &mut SiftDerivedBuild<'_>, ngranules: u32, preagg: bool) {
    build.reused_batches += 1;
    #[cfg(feature = "testing")]
    if preagg {
        // SAFETY: a counter of this backend.
        unsafe { sift_preagg_refresh_stats.summary_granules_reused += i64::from(ngranules) };
    }
}
