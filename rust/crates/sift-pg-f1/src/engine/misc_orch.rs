//! Row selections of a batch, and the texts of its rows.
use crate::engine::preagg_orch::SiftStrViewC;
pub(crate) use sift_f1_col::engine::row_bits::*;

pub(crate) unsafe fn text_bytes(view: &SiftStrViewC) -> &[u8] {
    let data = if view.len <= 12 {
        core::ptr::from_ref(view).cast::<u8>().wrapping_add(core::mem::offset_of!(SiftStrViewC, prefix))
    } else {
        usize::from_ne_bytes(view.u) as *const u8
    };
    unsafe { crate::guard::opt_slice(data, view.len as usize) }
}
