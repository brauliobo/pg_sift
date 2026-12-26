//! `?` form of a non-Ok `SiftStatus`.

use sift_abi::SiftStatus;

#[inline]
pub fn status_ok(st: SiftStatus) -> Result<(), SiftStatus> {
    if st.is_ok() { Ok(()) } else { Err(st) }
}
