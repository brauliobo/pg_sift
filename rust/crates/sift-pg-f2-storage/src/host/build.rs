//! Adds records to a derived index that is being made, and keeps count of what that costs.
use super::PendingPart;
use super::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedOutput, SiftDerivedRecord, SiftDerivedSourcePart};
use core::ptr::NonNull;
use sift_abi::handles::SiftBlockSort;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_derived::dir_codec::is_budget_hit;
use sift_f2_derived::ledger_ops::payload_slack_bytes;
use sift_f2_derived::record::{SIFT_DERIVED_GLOBAL_GEN, is_synthetic_gen};
use sift_f2_wire::abi_consts::derived_cube::{
    SIFT_DERIVED_CONTRIB_NODE, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_RETAINED,
};
use sift_f2_wire::abi_consts::shared::{
    F2C_PV_DER_CARRY_RECORDS, F2C_PV_DER_COPY_GRAN_SUFFIX, F2C_PV_DER_NOTE_PREV_TAIL,
};
use sift_f2_wire::caps::SIFT_DERIVED_LOOKUP_REFS;
use sift_host::SiftError;
use sift_host::pg_consts::ERRCODE_PROGRAM_LIMIT_EXCEEDED;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use std::collections::HashSet;

/// Several records may be of one source.
const SIFT_DERIVED_MULTI_GEN: u8 = 2;
const MAX_RECORDS: usize = PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedRecord>();

/// The tracker that counts the memory of a refresh, if one does.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BuildMem(Option<NonNull<CMemTracker>>);

impl BuildMem {
    /// # Safety
    /// The tracker must stay live and active while the build uses it.
    pub unsafe fn new(tracker: &mut CMemTracker) -> Self {
        Self(Some(NonNull::from(tracker)))
    }

    pub unsafe fn finish(self) {
        if let Some(tracker) = self.0 {
            unsafe { (crate::host::bindings().crt.sift_mem_end)(tracker.as_ptr()) }
        }
    }

    /// The bytes in use now. The tracker takes note of them.
    pub fn used(self) -> Result<usize, SiftError> {
        // SAFETY: `new` requires a live tracker.
        self.0.map_or(Ok(0), |tracker| {
            Ok(guard(|| unsafe { (crate::host::bindings().crt.sift_mem_used)(tracker.as_ptr()) })?)
        })
    }
}

/// The sort that puts the records of a refresh in the order of their sources.
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct RecordSort(NonNull<SiftBlockSort>);

impl RecordSort {
    /// # Safety
    /// The sort is of records, and it lives for as long as an output has this value.
    pub const unsafe fn new(sort: NonNull<SiftBlockSort>) -> Self {
        Self(sort)
    }

    pub const fn raw(self) -> NonNull<SiftBlockSort> {
        self.0
    }

    fn put(self, record: &SiftDerivedRecord) -> Result<(), SiftError> {
        // SAFETY: `new` requires a live sort of records.
        unsafe { (crate::host::bindings().preagg.sift_derived_sort_put)(self.0, record) }
    }
}

impl SiftDerivedOutput {
    fn put(&mut self, record: &SiftDerivedRecord) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        // SAFETY: a counter of this backend.
        unsafe {
            super::sift_link_streamed += 1;
        }
        self.last_gen = record.link.src_gen;
        self.lookup_refs |= record.link.flags & SIFT_DERIVED_LOOKUP_REFS != 0;
        self.has_slices |= record.is_slice();
        self.has_contrib_nodes |= record.link.flags & SIFT_DERIVED_CONTRIB_NODE != 0;
        if let Some(pending) = self.pending.filter(|_| record.link.derived_gen != 0) {
            pending.push(&PendingPart { pgen: record.part.part_gen, block: record.part.header_blk })?;
        }
        match (self.records, self.sort) {
            (Some(records), _) => records.push(record),
            (None, Some(sort)) => sort.put(record),
            (None, None) => Ok(()),
        }
    }
}

impl SiftDerivedLedger {
    /// Discards the superseded scope payloads before replaying the links to their replacements.
    ///
    /// # Safety
    /// The build owns the in-memory records and no reader retains a reference to them.
    pub unsafe fn reset_scope_records(&mut self) {
        // SAFETY: the build is the sole owner of the array.
        unsafe { self.records.free() };
        self.n = 0;
        self.header.total_derived_bytes = 0;
        self.total_slack_bytes = 0;
    }

    const fn slack(&self, record: &SiftDerivedRecord) -> u64 {
        if self.has_diag { payload_slack_bytes(record.link.derived_gen, record.part.nbytes) } else { 0 }
    }

    /// Adds the payload of `record` to the totals.
    pub const fn count_payload(&mut self, record: &SiftDerivedRecord) {
        self.header.total_derived_bytes += record.part.nbytes;
        self.total_slack_bytes += self.slack(record);
    }

    /// Takes the payload of `record` out of the totals.
    pub const fn uncount_payload(&mut self, record: &SiftDerivedRecord) {
        self.header.total_derived_bytes -= record.part.nbytes;
        self.total_slack_bytes -= self.slack(record);
    }
}

impl SiftDerivedBuild<'_> {
    /// The context that the build and its arrays live in.
    fn context(&self) -> McxtRef<'static> {
        // SAFETY: the guard of a build knows the context that the build was made in.
        unsafe { McxtRef::from_raw(self.guard.context().as_ptr()) }
    }

    /// Adds a record. The payload of a carried one was there before the refresh.
    pub fn append(&mut self, record: &SiftDerivedRecord, carried: bool) -> Result<(), SiftError> {
        self.mem.used()?;
        let (context, link) = (self.context(), &record.link);
        let ledger = &mut self.ledger;
        if ledger.len() == MAX_RECORDS {
            return Err(SiftError::host_sqlstate(ERRCODE_PROGRAM_LIMIT_EXCEEDED, "too many derived parts"));
        }
        let open = ledger.output.open;
        let last =
            if open { Some(ledger.output.last_gen) } else { ledger.records.last().map(|last| last.link.src_gen) };
        if ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS && last == Some(link.src_gen) {
            ledger.header.link_mode = SIFT_DERIVED_MULTI_GEN;
        }
        if open {
            ledger.output.put(record)?;
        } else {
            // SAFETY: the ledger of a build has its records for itself, in the context of the build.
            unsafe { ledger.records.push_sole(context, *record)? };
        }
        ledger.n += 1;
        ledger.has_diag = true;
        if !ledger.links_base_rows && !is_synthetic_gen(link.src_gen) && link.flags & SIFT_DERIVED_RETAINED == 0 {
            ledger.header.total_linked_rows += record.part.nrows;
        } else if link.src_gen == SIFT_DERIVED_GLOBAL_GEN {
            let bytes = record.part.nbytes.to_le_bytes();
            ledger.header.global_derived_bytes.iter_mut().zip(bytes).for_each(|(to, byte)| *to = byte);
        }
        if self.count_payload_once(record)? && !carried && link.derived_gen != 0 {
            self.source_written_bytes += record.part.nbytes;
        }
        Ok(())
    }

    /// Adds the payload of `record` to the totals, unless it is there from another granule. Says whether it did.
    pub fn count_payload_once(&mut self, record: &SiftDerivedRecord) -> Result<bool, SiftError> {
        let payload = record.link.derived_gen;
        if payload != 0 && self.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
            if self.seen_payloads.is_none() {
                self.seen_payloads = self.context().own(HashSet::new())?.into_mut();
            }
            if self.seen_payloads.as_mut().is_some_and(|seen| !seen.insert(payload)) {
                return Ok(false);
            }
        }
        self.ledger.count_payload(record);
        Ok(true)
    }

    /// Keeps the records of `source` from `at` on, which ends behind them.
    pub fn carry_records(
        &mut self,
        previous: &SiftDerivedLedger,
        source: &SiftDerivedSourcePart,
        at: &mut usize,
    ) -> Result<(), SiftError> {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_DER_CARRY_RECORDS);
        while let Some(record) = previous.next_of(source.part.part_gen, at)? {
            self.append(&record, true)?;
        }
        if source.reuse {
            self.count_carried_rows(source.part.nrows);
        }
        Ok(())
    }

    /// Keeps what is known of the granules of a source from `from` on.
    pub fn carry_granules_from(
        &mut self,
        previous: &SiftDerivedLedger,
        src_gen: u64,
        from: u32,
    ) -> Result<(), SiftError> {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_DER_COPY_GRAN_SUFFIX);
        let (mut at, mut next) = (previous.lower(src_gen)?, from);
        while let Some(mut record) = previous.next_of(src_gen, &mut at)? {
            let end = record.granule + record.granule_span();
            if end <= next {
                continue;
            }
            if record.granule > next || (record.granule < next && !record.cut(next, end - next, true)) {
                break;
            }
            self.append(&record, true)?;
            next = end;
        }
        Ok(())
    }

    /// Looks for a source after `at` that this refresh has not seen. `last_gen` is the last one that it has.
    pub fn note_missing_sources(
        &mut self,
        previous: &SiftDerivedLedger,
        at: usize,
        last_gen: u64,
    ) -> Result<(), SiftError> {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_DER_NOTE_PREV_TAIL);
        for at in at..previous.len() {
            let src_gen = previous.record(at)?.link.src_gen;
            if self.has_missing_prev || is_synthetic_gen(src_gen) {
                break;
            }
            self.has_missing_prev = src_gen != last_gen;
        }
        Ok(())
    }

    /// Whether the refresh has read as much as it may.
    pub fn budget_hit(&self) -> bool {
        let active = (crate::host::bindings().maint.sift_maint_step_active)();
        is_budget_hit(
            self.scan_cap,
            self.scanned_bytes,
            active,
            active
                && (crate::host::bindings().maint.sift_maint_step_spent)((crate::host::bindings()
                    .maint
                    .sift_f2_step_budget)()),
        )
    }

    /// Whether to stop before `next_granule`, because the refresh has read as much as it may.
    pub fn budget_yield(&mut self, next_granule: u32) -> bool {
        if self.no_yield || !self.budget_hit() {
            return false;
        }
        (self.yielded, self.yield_granule) = (true, next_granule);
        true
    }

    /// Reports rows that were read from the base relation.
    pub fn report_rows(&mut self, rows: u64) {
        if self.report_progress && rows != 0 {
            self.progress_rows = self.progress_rows.wrapping_add(rows);
            (crate::host::bindings().crt.sift_progress_build_rows)(rows.min(u64::from(u32::MAX)) as u32);
        }
    }

    /// Reports the rows that were read since `rescanned` and `reported` were the counts, and not reported yet.
    pub fn report_rows_since(&mut self, rescanned: u64, reported: u64) {
        let read = self.base_rows_rescanned.saturating_sub(rescanned);
        self.report_rows(read.saturating_sub(self.progress_rows.saturating_sub(reported)));
    }

    fn note_reused_rows(&mut self, copied: u64, carried: u64) {
        self.copied_rows = self.copied_rows.wrapping_add(copied);
        self.carried_rows = self.carried_rows.wrapping_add(carried);
        if self.report_progress {
            (crate::host::bindings().preagg.sift_progress_build_reused)(copied, carried);
        }
    }

    /// Counts rows whose summaries were copied into a new payload.
    pub fn count_copied_rows(&mut self, rows: u64) {
        self.note_reused_rows(rows, 0);
    }

    /// Counts rows whose payload stays.
    pub fn count_carried_rows(&mut self, rows: u64) {
        self.note_reused_rows(0, rows);
    }
}
