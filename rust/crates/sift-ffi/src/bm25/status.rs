//! `?` and early-return forms of a non-Ok `SiftStatus`.

use sift_abi::SiftStatus;

#[inline]
pub(crate) fn status_ok(st: SiftStatus) -> Result<(), SiftStatus> {
    if st.is_ok() { Ok(()) } else { Err(st) }
}

/// Returns a non-Ok `SiftStatus` from the enclosing function.
#[macro_export]
macro_rules! st_try {
    ($st:expr) => {{
        let st: ::sift_abi::SiftStatus = $st;
        if !st.is_ok() {
            return st;
        }
    }};
}
