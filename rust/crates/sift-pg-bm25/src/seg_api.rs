use crate::host::unwrap_or_raise;
use crate::query_api::{checked_call, checked_res};
use crate::seg_abi::{
    CDocMap, CSiftAttrBlock, CSiftAttrSrc, CSiftDocChunk, CSiftScoreRef, CSiftSegment,
};
use crate::segment::{
    docmap_rs, indexed_rs, loaded_rs, seg_docs_next_rs, seg_page_rs, seg_sb_dirty_rs,
    sift_rs_r3_seg_attr_ncols, sift_rs_r3_seg_block_attr, sift_rs_r3_seg_open,
};
use crate::writer::{
    CSiftSegmentWriter, sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_adopt_fst,
    sift_rs_r3_segw_adopt_range, sift_rs_r3_segw_attrs, sift_rs_r3_segw_begin,
    sift_rs_r3_segw_begin_range, sift_rs_r3_segw_begin_term, sift_rs_r3_segw_captured_attrs,
    sift_rs_r3_segw_end_term, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish,
    sift_rs_r3_segw_finish_docs, sift_rs_r3_segw_range_entry, sift_rs_r3_segw_receive_term,
};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftPostingWriter;
use sift_abi::{HostMemCtx, HostRel};
/* ---- Segment Writer C-ABI entrypoints ---- */
pub unsafe extern "C" fn sift_segw_begin(
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    positions: bool,
    budget: usize,
) -> *mut CSiftSegmentWriter {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_begin(wt, seg_gen, ref_p, mcxt, positions, budget) })
}
pub unsafe fn sift_segw_fields(w: *mut CSiftSegmentWriter, nfields: c_int) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_fields(w, nfields) });
}
pub unsafe fn sift_segw_attrs(w: *mut CSiftSegmentWriter, src: *const CSiftAttrSrc) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_attrs(w, src) });
}
pub unsafe fn sift_segw_captured_attrs(w: *mut CSiftSegmentWriter, layout: u16) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_captured_attrs(w, layout) });
}
pub unsafe fn sift_segw_add_docs_attrs(
    w: *mut CSiftSegmentWriter,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    values: *const i64,
    nulls: *const u8,
    n: c_int,
) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_add_docs_attrs(w, keys, dl, fdl, values, nulls, n) });
}
pub unsafe extern "C" fn sift_segw_add_docs(
    w: *mut CSiftSegmentWriter,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    n: c_int,
) {
    unsafe { sift_segw_add_docs_attrs(w, keys, dl, fdl, ptr::null(), ptr::null(), n) };
}
pub unsafe fn sift_segw_finish_docs(w: *mut CSiftSegmentWriter) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_finish_docs(&mut *w) });
}
pub unsafe extern "C" fn sift_segw_begin_term(
    w: *mut CSiftSegmentWriter,
    term: *const c_char,
    len: c_int,
) -> *mut SiftPostingWriter {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_begin_term(w, term.cast::<u8>(), len) }).cast()
}
pub unsafe extern "C" fn sift_segw_end_term(w: *mut CSiftSegmentWriter) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_end_term(w) });
}
pub unsafe fn sift_segw_begin_range(
    post: *mut sift_pg_base::abi::engine::CStreamWriter,
    ent: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    f21: bool,
) -> *mut CSiftSegmentWriter {
    unwrap_or_raise(unsafe {
        sift_rs_r3_segw_begin_range(post, ent, None, ptr::null_mut(), ref_p, mcxt, f21)
    })
}
pub unsafe fn sift_segw_begin_emit(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    emit: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    arg: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    f21: bool,
) -> *mut CSiftSegmentWriter {
    unwrap_or_raise(unsafe {
        sift_rs_r3_segw_begin_range(sw, ptr::null_mut(), emit, arg, ref_p, mcxt, f21)
    })
}
pub unsafe fn sift_segw_receive_term(
    w: *mut CSiftSegmentWriter,
    term: *const c_char,
    len: c_int,
    info: &mut SiftTermInfo,
    read_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
) {
    unwrap_or_raise(unsafe {
        sift_rs_r3_segw_receive_term(w, term.cast::<u8>(), len, info, read_cb, arg)
    });
}
pub unsafe fn sift_segw_adopt_fst(
    w: *mut CSiftSegmentWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
    estimate: u64,
) {
    unsafe { sift_rs_r3_segw_adopt_fst(w, sp, estimate) };
}
pub unsafe fn sift_segw_range_entry(
    ent: *mut c_void,
    term: *mut c_char,
    info: &mut SiftTermInfo,
) -> c_int {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_range_entry(ent, term.cast::<u8>(), info) })
}
pub unsafe fn sift_segw_adopt_range(
    w: *mut CSiftSegmentWriter,
    post: *mut c_void,
    ent: *mut c_void,
    nterms: u64,
    ref_p: *const CSiftScoreRef,
) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_adopt_range(w, post, ent, nterms, ref_p) });
}
pub unsafe extern "C" fn sift_segw_finish(w: *mut CSiftSegmentWriter, entry: *mut SiftSegEntry) {
    unwrap_or_raise(unsafe { sift_rs_r3_segw_finish(w, entry) });
}
/* ---- Segment Reader & DocMap C-ABI entrypoints ---- */
pub unsafe extern "C" fn sift_seg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftSegment {
    let mut seg = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_seg_open(index, entry, mcxt, false, &mut seg, eb)) };
    seg
}
pub unsafe fn sift_seg_open_once(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> *mut CSiftSegment {
    let mut seg = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_seg_open(index, entry, mcxt, true, &mut seg, eb)) };
    seg
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn docmap(seg: *mut CSiftSegment) -> *mut CDocMap {
    checked_res(|eb| unsafe { docmap_rs(&mut *seg, eb) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loaded(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    checked_res(|eb| unsafe { loaded_rs(&mut *seg, &*dc, eb) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn indexed(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    checked_res(|eb| unsafe { indexed_rs(&mut *seg, &*dc, eb) })
}
pub unsafe extern "C" fn sift_seg_docs_next(
    seg: *mut CSiftSegment,
    sb: u32,
    dc: *mut CSiftDocChunk,
) -> bool {
    checked_res(|eb| unsafe { seg_docs_next_rs(&mut *seg, sb, &mut *dc, eb) })
}
pub unsafe fn sift_seg_docs(seg: *mut CSiftSegment, sb: u32, dc: &mut CSiftDocChunk) -> bool {
    unsafe { sift_seg_docs_next(seg, sb, dc) && (*dc).sb == sb }
}
pub unsafe extern "C" fn sift_seg_sb_dirty(seg: *mut CSiftSegment, sb: u32) -> bool {
    checked_res(|eb| unsafe { seg_sb_dirty_rs(&mut *seg, sb, eb) })
}
pub unsafe extern "C" fn sift_seg_page(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    present: *mut u64,
    dl: *mut *const u16,
) -> bool {
    checked_res(|eb| unsafe { seg_page_rs(&mut *seg, &*dc, page as usize, present, dl, eb) })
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
