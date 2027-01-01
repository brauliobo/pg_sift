use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::preagg::{sift_format_version, sift_format_write_ceiling};
use sift_f2_derived::dir_codec::wants_v4_dir;
pub(crate) unsafe fn sift_derived_dir_wants_v4(
    ledger: &SiftDerivedLedger,
    previous: Option<&SiftDerivedLedger>,
) -> bool {
    unsafe {
        let f25_ok = sift_format_write_ceiling >= 5 && sift_format_version >= 5;
        let prev_v4 = previous.is_some_and(|p| p.v4);
        wants_v4_dir(f25_ok, prev_v4, ledger.n, ledger.validated.count)
    }
}
