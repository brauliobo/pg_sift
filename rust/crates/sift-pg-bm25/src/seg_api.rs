use crate::SiftSegEntry;
use crate::host::unwrap_or_raise;
use crate::writer::{CSiftSegmentWriter, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish, sift_rs_r3_segw_finish_docs};
use core::ffi::c_int;
/* ---- Segment Writer C-ABI entrypoints ---- */
pub fn sift_segw_fields(w: &mut CSiftSegmentWriter<'_>, nfields: c_int) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_fields(w, nfields) });
}
pub fn sift_segw_finish_docs(w: &mut CSiftSegmentWriter<'_>) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_finish_docs(w) });
}
pub fn sift_segw_finish(w: &mut CSiftSegmentWriter<'_>, entry: &mut SiftSegEntry) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_finish(w, entry) });
}
