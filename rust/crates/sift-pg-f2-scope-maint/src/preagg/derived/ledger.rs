use crate::guard::{opt_slice, opt_slice_mut};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use core::ffi::c_int;
use core::mem::size_of;
use sift_f2_derived::ledger_ops::{compare_ledger_records, payload_slack_bytes};
use sift_f2_derived::orchestrate::{LedgerFacts, PublishDiff};
use sift_f2_derived::record::{DerivedRecord, is_lookup_route_gen};
use sift_f2_wire::caps::SiftDerivedLinkMode;
use sift_host::SiftError;
use std::collections::HashSet;
/// The records of a ledger that is held in memory.
///
/// # Safety
/// `l` owns `l.n` initialized records at `l.records`, unless that is null.
pub(crate) unsafe fn ledger_records(l: &SiftDerivedLedger) -> &[SiftDerivedRecord] {
    unsafe { opt_slice(l.records, l.n.max(0) as usize) }
}
/// The validated epochs of a ledger, empty when they were not read.
///
/// # Safety
/// `l` owns `l.validated.count` initialized epochs at `l.epochs`, unless that is null.
pub(crate) unsafe fn validated_epochs(l: &SiftDerivedLedger) -> &[SiftDerivedEpoch] {
    unsafe { opt_slice(l.epochs, l.validated.count as usize) }
}
pub(crate) const fn ledger_facts(l: &SiftDerivedLedger) -> LedgerFacts {
    LedgerFacts {
        v3: l.v3,
        state: l.header.derived_state,
        link_mode: l.header.link_mode,
        resume_gen: l.resume.src_gen,
        synced_version: l.header.synced_base_manifest_version,
        validated_version: l.validated.version,
        validated_count: l.validated.count,
        records: l.n,
        has_dv: l.has_dv,
        keyed: l.keyed,
    }
}
/// What `next` changes against the published ledger.
pub(crate) fn publish_diff(
    next: &SiftDerivedLedger,
    previous: &SiftDerivedLedger,
    records_same: bool,
    cert_changed: bool,
    full_rebuild: bool,
) -> PublishDiff {
    PublishDiff {
        records_same,
        cert_changed,
        totals_changed: next.links_base_rows != previous.links_base_rows
            || next.scope_absorbed != previous.scope_absorbed
            || next.header.total_linked_rows != previous.header.total_linked_rows
            || next.corr_ack_seq != previous.corr_ack_seq
            || next.resume != previous.resume,
        synced_changed: next.header.synced_base_manifest_version != previous.header.synced_base_manifest_version,
        full_rebuild,
    }
}
/// Puts the records in ledger order and marks sources that got several summaries.
///
/// # Safety
/// As [`ledger_records`], and nothing else refers to the records.
pub(crate) unsafe fn order_ledger(l: &mut SiftDerivedLedger) {
    let mode = l.header.link_mode;
    let order = |a: &SiftDerivedRecord, b: &SiftDerivedRecord| {
        compare_ledger_records(
            mode,
            a.link.src_gen,
            a.link.derived_gen,
            a.granule,
            b.link.src_gen,
            b.link.derived_gen,
            b.granule,
        )
        .cmp(&0)
    };
    let records = unsafe { opt_slice_mut(l.records, l.n.max(0) as usize) };
    if !records.is_sorted_by(|a, b| order(a, b).is_le()) {
        sift_host::sort::sort_unstable_by(records, &mut |a, b| order(a, b));
    }
    if mode != SiftDerivedLinkMode::GranuleLinks as u8
        && records.windows(2).any(|w| w[0].link.src_gen == w[1].link.src_gen)
    {
        l.header.link_mode = SiftDerivedLinkMode::MultiGen as u8;
    }
}
pub(crate) fn decode_record(rec: &SiftDerivedRecord) -> Result<DerivedRecord, SiftError> {
    const { assert!(size_of::<SiftDerivedRecord>() == DerivedRecord::WIRE_SIZE) };
    let bytes = unsafe { opt_slice(core::ptr::from_ref(rec).cast::<u8>(), DerivedRecord::WIRE_SIZE) };
    DerivedRecord::decode(bytes)
}
pub(crate) fn slack_bytes(records: &[SiftDerivedRecord]) -> u64 {
    records.iter().map(|r| payload_slack_bytes(r.link.derived_gen, r.part.nbytes)).sum()
}
/// Writes the index of the first record of every summary part, and returns how many there are.
pub(crate) fn payload_reps(records: &[SiftDerivedRecord], routes: bool, out: &mut [c_int]) -> c_int {
    let mut seen = HashSet::with_capacity(records.len());
    let first = records.iter().enumerate().filter(|(_, r)| {
        r.link.derived_gen != 0 && (routes || !is_lookup_route_gen(r.link.src_gen)) && seen.insert(r.link.derived_gen)
    });
    let mut found = 0;
    for (dst, (i, _)) in out.iter_mut().zip(first) {
        *dst = i as c_int;
        found += 1;
    }
    found
}
