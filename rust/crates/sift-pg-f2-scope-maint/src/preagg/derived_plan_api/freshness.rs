//! Whether a derived index still says what its base says.
use crate::f2::consts::{F2C_PV_DER_SOURCE_CURRENT, SIFT_PREAGG_GLOBAL};
use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_READY, SIFT_DERIVED_SRC_PATCHED,
    SIFT_F2_HOST_TABLE, f2c_phase_visit,
};
use crate::f2::preagg::derived_host_plan::CPlanSnapshot;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_index_has_lookup;
use crate::f2::preagg::pdl::preagg::sift_preagg_index_granularity;
use crate::preagg::api::abi::{CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use crate::preagg::api::am::sift_preagg_certified_lookup_current;
use crate::preagg::api::cd_stamp::stale_granules;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::derived::epochs::SiftDerivedEpoch;

use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::ledger_ops::cmp_epoch;
use sift_host::SiftError;
use sift_pg_base::pg::guard;

/// A derived index, the base it is made from, and what its ledger says of both.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceCheck<'a> {
    index: &'a HostRel,
    ops: &'a CDerivedOps,
    base: &'a CDerivedBase,
    snapshot: Option<&'a CPlanSnapshot>,
    spec: Option<&'a CPreaggIndexSpec>,
    ledger: &'a SiftDerivedLedger,
    lookups: bool,
}

impl<'a> SourceCheck<'a> {
    /// A check of the parts of `base` in `snapshot`. The kind of index asks its lookup tables too when `lookups` is set.
    ///
    /// # Safety
    /// What the records point to is valid for `'a`.
    pub(crate) const unsafe fn new(
        index: &'a HostRel,
        ops: &'a CDerivedOps,
        base: &'a CDerivedBase,
        snapshot: Option<&'a CPlanSnapshot>,
        spec: Option<&'a CPreaggIndexSpec>,
        ledger: &'a SiftDerivedLedger,
        lookups: bool,
    ) -> Self {
        Self { index, ops, base, snapshot, spec, ledger, lookups }
    }

    /// Whether the last complete refresh saw the part with the deletes that it has now.
    fn validated(&self, source: &SiftDerivedSourcePart) -> bool {
        let (ledger, part) = (self.ledger, &source.part);
        if ledger.validated.count == 0
            || ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS
            || (ledger.resume.src_gen == 0 && ledger.validated.count > ledger.n as u32)
        {
            return false;
        }
        let key = SiftDerivedEpoch { src_gen: part.part_gen, dv_gen: 0, ndead: 0, part_id: source.part_id, settled: 0 };
        let dv_gen = if part.dv_blk == INVALID_BLOCK_NUMBER { 0 } else { part.dv_gen };
        let settled = part.flags & SIFT_PART_FLAG_DV_SETTLED as u16 != 0;
        ledger.epochs.binary_search_by(|epoch| cmp_epoch(epoch, &key)).is_ok_and(|at| {
            let epoch = &ledger.epochs[at];
            epoch.dv_gen == dv_gen && epoch.ndead == part.ndead && epoch.settled == u32::from(settled)
        })
    }

    fn record_current(
        &self,
        source: &SiftDerivedSourcePart,
        record: &SiftDerivedRecord,
        validated: bool,
    ) -> Result<bool, SiftError> {
        let (index, base) = (self.index.as_ptr().cast(), if self.lookups { self.base } else { ptr::null() });
        // SAFETY: the relation is open, and `new` promises the rest.
        Ok(guard(|| unsafe {
            (validated || self.ops.reuse_part.is_some_and(|reuse| reuse(index, source, record)))
                && self.ops.check_source.is_none_or(|check| check(index, base, record, self.ledger.verdict))
        })?)
    }

    /// Whether the index holds one group of a table that keeps its own changed columns.
    fn is_table_global(&self) -> Result<bool, SiftError> {
        // SAFETY: `new` promises that the store and its host are valid.
        Ok(guard(|| unsafe {
            self.base.store.as_ref().is_some_and(|store| (*store.host).host_kind == SIFT_F2_HOST_TABLE)
                && sift_preagg_index_granularity(self.index.as_ptr()) == SIFT_PREAGG_GLOBAL
        })?)
    }

    fn deltas_current(&self, source: &SiftDerivedSourcePart) -> Result<bool, SiftError> {
        let Self { index, base, spec, snapshot, ledger, .. } = *self;
        // SAFETY: as in `record_current`.
        Ok(!unsafe { stale_granules(index, base, spec, snapshot, ledger, source, None) }?)
    }

    fn lookups_certified(&self) -> Result<bool, SiftError> {
        // SAFETY: as in `record_current`.
        Ok(guard(|| unsafe {
            derived_epochs_sufficient(
                self.index.as_ptr().cast::<sift_abi::HostRel>().as_ref(),
                self.ops,
                None,
                self.ledger,
            )
        })?)
    }

    /// Whether the records of a part, of which `first` is the first one, are true of it now.
    pub(crate) fn current(&self, source: &SiftDerivedSourcePart, first: &SiftDerivedRecord) -> Result<bool, SiftError> {
        f2c_phase_visit(F2C_PV_DER_SOURCE_CURRENT);
        let ledger = self.ledger;
        let validated = self.validated(source);
        if validated && !source.patched && !ledger.has_batch_cd && self.lookups_certified()? {
            return Ok(true);
        }
        if !self.record_current(source, first, validated)? {
            return Ok(false);
        }
        let has_deltas = |record: &SiftDerivedRecord| record.link.flags & SIFT_DERIVED_BATCH_CD != 0;
        let mut deltas = source.patched || has_deltas(first);
        if ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
            let mut covered = first.granule_span();
            let mut at = ledger.lower(first.link.src_gen)? + 1;
            while let Some(record) = ledger.next_of(first.link.src_gen, &mut at)? {
                if !self.record_current(source, &record, validated)? {
                    return Ok(false);
                }
                deltas |= has_deltas(&record);
                covered += record.granule_span();
            }
            if covered != source.part.ngranules {
                return Ok(false);
            }
        } else if deltas
            && source.patched
            && first.link.flags & SIFT_DERIVED_SRC_PATCHED != 0
            && self.ops.kind == SIFT_AM_PREAGG
            && self.is_table_global()?
        {
            return Ok(true);
        }
        Ok(!deltas || self.ops.kind != SIFT_AM_PREAGG || self.deltas_current(source)?)
    }

    /// [`current`](Self::current), without a look at a part that is known to be as it was.
    pub(super) fn checked(&self, source: &SiftDerivedSourcePart, first: &SiftDerivedRecord) -> Result<bool, SiftError> {
        if !source.unchanged {
            return self.current(source, first);
        }
        #[cfg(feature = "testing")]
        // SAFETY: a setting that only this backend writes.
        if unsafe { super::sift_test_derived_change_audit } {
            debug_assert!(self.current(source, first)?);
        }
        Ok(true)
    }
}

/// Whether the epochs of a ledger alone say that the index is current.
///
/// # Safety
/// The relation is open, and what the records point to is valid. `meta` is its metapage when present.
pub(crate) unsafe fn derived_epochs_sufficient(
    index: Option<&HostRel>,
    ops: &CDerivedOps,
    meta: Option<&crate::preagg::api::abi::CColMetaPageData>,
    ledger: &SiftDerivedLedger,
) -> bool {
    // SAFETY: the caller upholds the same contract.
    unsafe {
        ledger.header.derived_state == SIFT_DERIVED_READY
            && (ops.kind != SIFT_AM_PREAGG
                || ops.check_source.is_none()
                || !sift_host_derived_index_has_lookup(index)
                || sift_preagg_certified_lookup_current(index, meta, ledger))
    }
}
