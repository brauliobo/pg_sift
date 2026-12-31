//! Row selections of a batch, and the texts of its rows.
use crate::engine::preagg_orch::SiftStrViewC;
use core::ffi::c_char;
pub(crate) use sift_f1_col::engine::row_bits::*;

/// The address and the length of a text. A short one lies in the view itself.
pub(crate) const fn text_parts(view: &SiftStrViewC) -> (*const c_char, u32) {
    let data = if view.len <= 12 { view.prefix.as_ptr().cast() } else { usize::from_ne_bytes(view.u) as *const c_char };
    (data, view.len)
}
