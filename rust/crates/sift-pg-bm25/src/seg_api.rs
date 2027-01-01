use crate::SiftSegEntry;
use crate::host::unwrap_or_raise;
use crate::query_api::checked_call;
use crate::seg_abi::{CDocMap, CSiftAttrBlock, CSiftDocChunk, CSiftSegment};
use crate::segment::{
    docmap_rs, indexed_rs, loaded_rs, seg_docs_next_rs, sift_rs_r3_seg_attr_ncols, sift_rs_r3_seg_block_attr,
    sift_rs_r3_seg_open,
};
use crate::writer::{CSiftSegmentWriter, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish, sift_rs_r3_segw_finish_docs};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
/* ---- Segment Writer C-ABI entrypoints ---- */
pub unsafe fn sift_segw_fields(w: *mut CSiftSegmentWriter<'_>, nfields: c_int) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_fields(&mut *w, nfields) });
}
pub unsafe fn sift_segw_finish_docs(w: *mut CSiftSegmentWriter<'_>) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_finish_docs(&mut *w) });
}
pub unsafe fn sift_segw_finish(w: *mut CSiftSegmentWriter<'_>, entry: *mut SiftSegEntry) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_finish(w, entry) });
}
pub unsafe fn sift_seg_open(index: &HostRel, entry: *const SiftSegEntry, mcxt: *mut HostMemCtx) -> *mut CSiftSegment {
    let mut seg = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_seg_open(index.as_ptr(), entry, mcxt.as_ref(), false, &mut seg, eb)) };
    seg
}
pub unsafe fn sift_seg_open_once(
    index: &HostRel,
    entry: *const SiftSegEntry,
    mcxt: Option<&HostMemCtx>,
) -> *mut CSiftSegment {
    let mut seg = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_seg_open(index.as_ptr(), entry, mcxt, true, &mut seg, eb)) };
    seg
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn docmap(seg: *mut CSiftSegment) -> *mut CDocMap {
    unwrap_or_raise(unsafe { docmap_rs(&mut *seg) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loaded(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    unwrap_or_raise(unsafe { loaded_rs(&mut *seg, &*dc) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn indexed(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    unwrap_or_raise(unsafe { indexed_rs(&mut *seg, &*dc) })
}
pub unsafe fn sift_seg_docs_next(seg: &mut CSiftSegment, sb: u32, dc: *mut CSiftDocChunk) -> bool {
    unwrap_or_raise(unsafe { seg_docs_next_rs(&mut *seg, sb, &mut *dc) })
}
pub unsafe fn sift_seg_docs(seg: &mut CSiftSegment, sb: u32, dc: &mut CSiftDocChunk) -> bool {
    unsafe { sift_seg_docs_next(seg, sb, dc) && (*dc).sb == sb }
}
pub unsafe fn sift_seg_attr_ncols(seg: *mut CSiftSegment) -> c_int {
    let mut n: c_int = 0;
    unsafe { checked_call(|eb| sift_rs_r3_seg_attr_ncols(seg, &mut n, eb)) };
    n
}
pub unsafe fn sift_seg_block_attr(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    block: c_int,
    want: u32,
    col: c_int,
    out: *mut CSiftAttrBlock,
) {
    unsafe { checked_call(|eb| sift_rs_r3_seg_block_attr(seg, dc, block, want, col, out, eb)) };
}
