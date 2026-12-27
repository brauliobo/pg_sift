//! Live C-ABI FFI exports replacing pure V4 leaf/root decode logic in
//! `src/col/f2/derived/ledger_dir_v4.c`, backed by `sift-f2-derived::{v4_leaf, dir_codec}`.

use sift_f2_derived::dir_codec::wants_v4_dir;

use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::preagg::sift_format_version;
use crate::preagg::sift_format_write_ceiling;

/// Returns true iff the ledger should be written in Format 2.5 V4 directory format.
///
/// # Safety
/// `ledger` must be valid; `previous` must be null or valid.
pub(crate) unsafe fn sift_derived_dir_wants_v4(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let f25_ok = sift_format_write_ceiling >= 5 && sift_format_version >= 5;
        let Some(led) = ledger.as_ref() else {
            return false;
        };
        let prev_v4 = previous.as_ref().is_some_and(|p| p.v4);
        wants_v4_dir(f25_ok, prev_v4, led.n, led.validated.count)
    }
}
