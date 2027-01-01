pub(crate) use crate::f2::preagg::derived_ledger_api::dir::sift_fsm_release;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub(crate) mod carry;
pub mod chain_io;
pub mod dir;
pub mod epochs;
pub mod read;
pub mod retain;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
pub(super) use crate::f2::preagg::common::{
    SIFT_DERIVED_LOOKUP_REFS, SIFT_DERIVED_READY, SIFT_DERIVED_RETAINED, SIFT_FSM_QUEUE_CAP,
};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::io_read::ledgers_equal;
use core::ffi::c_int;
use core::ptr;
pub(crate) use retain::*;
use sift_f2_derived::ledger_ops::compare_ledger_records;
use sift_host::SiftError;
pub(crate) fn sift_derived_record_cmp(
    ledger: &SiftDerivedLedger,
    a: &SiftDerivedRecord,
    b: &SiftDerivedRecord,
) -> c_int {
    let (lm, ra, rb) = (ledger.header.link_mode, a, &*b);
    compare_ledger_records(
        lm,
        ra.link.src_gen,
        ra.link.derived_gen,
        ra.granule,
        rb.link.src_gen,
        rb.link.derived_gen,
        rb.granule,
    )
}
pub unsafe extern "C" fn sift_derived_get(
    ledger: *const SiftDerivedLedger,
    i: c_int,
    r: *mut SiftDerivedRecord,
) -> *mut SiftDerivedRecord {
    unsafe {
        r.write(crate::pg_result_val(ptr::null_mut(), || (*ledger).record(i as usize)));
        r
    }
}
/// The record that `find` finds, in the ledger when it is in memory there and in the current context otherwise.
unsafe fn found_record(
    ledger: &SiftDerivedLedger,
    find: impl FnOnce(&SiftDerivedLedger) -> Result<Option<(usize, SiftDerivedRecord)>, SiftError>,
) -> *const SiftDerivedRecord {
    unsafe {
        crate::pg_result_val(ptr::null_mut(), || {
            Ok(match find(ledger)? {
                None => ptr::null(),
                Some((at, _)) if ledger.spool().is_none() => &raw const ledger.records[at],
                Some((_, record)) => ptr::from_mut(McxtRef::from_raw(ptr::null_mut()).alloc(record)?),
            })
        })
    }
}
pub unsafe extern "C" fn sift_derived_record(
    ledger: *const SiftDerivedLedger,
    src_gen: u64,
) -> *const SiftDerivedRecord {
    unsafe { found_record(&*ledger, |ledger| ledger.find(src_gen)) }
}
pub unsafe fn sift_derived_granule_record(
    ledger: &SiftDerivedLedger,
    src_gen: u64,
    g: u32,
) -> *const SiftDerivedRecord {
    unsafe { found_record(ledger, |ledger| ledger.find_granule(src_gen, g)) }
}
pub(crate) unsafe fn derived_same_records(a: &SiftDerivedLedger, b: &SiftDerivedLedger) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_SAME_RECORDS);
    unsafe { a.n == b.n && crate::pg_result_val(ptr::null_mut(), || ledgers_equal(a, b, false)) }
}
pub(crate) fn derived_cert_changed(next: &SiftDerivedLedger, prev: &SiftDerivedLedger) -> bool {
    let (nr, pr) = (&*next, prev);
    nr.lookup_certified != pr.lookup_certified || (nr.lookup_certified && nr.certified_lookup != pr.certified_lookup)
}
