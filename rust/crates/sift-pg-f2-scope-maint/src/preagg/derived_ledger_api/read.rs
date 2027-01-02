//! Reads of a whole derived ledger for code that keeps nothing of it.
use super::SIFT_DERIVED_READY;
use super::epochs::sift_derived_ledger_read;
use crate::f2::preagg::derived::demand::sift_derived_same_base;
use crate::f2::preagg::pdl::derived_am::sift_derived_part_id;
use crate::f2::preagg::pdl::derived_bind::sift_derived_identity;
use crate::host::{sift_col_meta_read, sift_horizon_read_guard, sift_horizon_read_unguard};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::{CDerivedBase, DerivedEntry, SiftDerivedLedger};
use std::collections::HashSet;

crate::scope::store::pg::pg_safe_fns! {
    read_whole(index: &HostRel, meta: &SiftColMetaPageData) -> Result<SiftDerivedLedger, SiftError> => {
let mut ledger = SiftDerivedLedger::new_zeroed();
    // SAFETY: the relation is open, and the reader fills the ledger.
    guard(|| { sift_derived_ledger_read(index.as_ptr(), ptr::from_ref(meta).cast(), &mut ledger, false) })?;
    Ok(ledger)
    };
}

crate::scope::store::pg::pg_safe_fns! {
    pub visit_derived(index: &HostRel, meta: &SiftColMetaPageData, visit: &mut dyn FnMut(DerivedEntry<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> => {
let mut ledger = read_whole(index, meta)?;
    // SAFETY: the relation is open.
    let part_id = guard(|| { sift_derived_part_id(index.as_ptr()) })?;
    ledger.blocks.iter().try_for_each(|&block| visit(DerivedEntry::DirectoryPage(block)))?;
    let mut seen = HashSet::with_capacity(ledger.records.len());
    for part in ledger.records.iter().map(|record| &record.part) {
        if part.part_gen != 0 && seen.insert(part.part_gen) {
            visit(DerivedEntry::Payload { part_id, part })?;
        }
    }
    // SAFETY: the reader made the arrays for this ledger alone.
    {
        ledger.blocks.free();
        ledger.records.free();
    }
    Ok(())
    };
}

crate::scope::store::pg::pg_safe_fns! {
    pub count_derived_payloads(index: &HostRel) -> Result<c_int, SiftError> => {
// SAFETY: the relation is open, and the horizon is guarded while the pages are read.
    let ledger = guard(|| {
        let guarded = sift_horizon_read_guard(index.as_ptr());
        let meta = sift_col_meta_read(index.as_ptr());
        let mut ledger = SiftDerivedLedger::new_zeroed();
        sift_derived_ledger_read(index.as_ptr(), (&raw const meta).cast(), &mut ledger, false);
        sift_horizon_read_unguard(index.as_ptr(), guarded);
        ledger
    })?;
    Ok(ledger.records.iter().filter(|record| record.link.derived_gen != 0).count() as c_int)
    };
}

crate::scope::store::pg::pg_safe_fns! {
    /// Fills `ledger` and tells whether a plan can use it: it is complete and was built from `base`.
    ///
    /// # Safety
    /// `base` is bound to an open relation.
    pub read_ready_ledger(index: &HostRel, base: *const CDerivedBase, ledger: &mut SiftDerivedLedger, header_only: bool,) -> Result<bool, SiftError> => {
// SAFETY: the relation is open, and the caller vouches for `base`.
    let ready = guard(|| {
        let meta = sift_col_meta_read(index.as_ptr());
        if meta.nderived_links == 0 {
            return false;
        }
        sift_derived_ledger_read(index.as_ptr(), (&raw const meta).cast(), ledger, header_only);
        let identity = sift_derived_identity(base, index.as_ptr());
        ledger.header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&identity, &ledger.header)
    })?;
    Ok(ready)
    };
}
