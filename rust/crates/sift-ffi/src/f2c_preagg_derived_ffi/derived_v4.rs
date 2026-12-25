//! Live C-ABI FFI exports replacing pure V4 leaf/root decode logic in
//! `src/col/f2/derived/ledger_dir_v4.c`, backed by `sift-f2-derived::{v4_leaf, dir_codec}`.

use sift_f2_derived::dir_codec::wants_v4_dir;

use super::derived_abi::SiftDerivedLedger;
use super::{sift_format_version, sift_format_write_ceiling};

/// Returns true iff the ledger should be written in Format 2.5 V4 directory format.
///
/// # Safety
/// `ledger` must be valid; `previous` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_dir_wants_v4(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: PG format version GUCs.
    let f25_ok = unsafe { sift_format_write_ceiling >= 5 && sift_format_version >= 5 };
    // SAFETY: `ledger` is null or valid per caller contract.
    let Some(led) = (unsafe { ledger.as_ref() }) else {
        return false;
    };
    // SAFETY: `previous` is null or valid per caller contract.
    let prev_v4 = unsafe { previous.as_ref() }.is_some_and(|p| p.v4);
    wants_v4_dir(f25_ok, prev_v4, led.n, led.validated.count)
}
