//! `?` and early-return forms of a non-Ok `SiftStatus`.

use sift_abi::SiftStatus;

#[inline]
pub(crate) fn status_ok(st: SiftStatus) -> Result<(), SiftStatus> {
    if st.is_ok() { Ok(()) } else { Err(st) }
}
