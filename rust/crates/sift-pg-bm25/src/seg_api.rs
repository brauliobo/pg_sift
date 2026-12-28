use crate::query_api::{check_r3, checked_call};
use crate::seg_abi::{
    CDocMap, CSiftAttrBlock, CSiftAttrSrc, CSiftDocChunk, CSiftScoreRef, CSiftSegment,
};
use crate::segment::{
    sift_rs_r3_docmap, sift_rs_r3_indexed, sift_rs_r3_loaded, sift_rs_r3_seg_attr_ncols,
    sift_rs_r3_seg_block_attr, sift_rs_r3_seg_docs_next, sift_rs_r3_seg_open, sift_rs_r3_seg_page,
    sift_rs_r3_seg_sb_dirty,
};
use crate::writer::{
    CSiftSegmentWriter, SiftRsR3SegwAddDocsAttrsArgs, SiftRsR3SegwBeginArgs,
    SiftRsR3SegwBeginRangeArgs, sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_adopt_fst,
    sift_rs_r3_segw_adopt_range, sift_rs_r3_segw_attrs, sift_rs_r3_segw_begin,
    sift_rs_r3_segw_begin_range, sift_rs_r3_segw_begin_term, sift_rs_r3_segw_captured_attrs,
    sift_rs_r3_segw_end_term, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish,
    sift_rs_r3_segw_finish_docs, sift_rs_r3_segw_range_entry, sift_rs_r3_segw_receive_term,
};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftPostingWriter;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
/* ---- Segment Writer C-ABI entrypoints ---- */
pub unsafe extern "C" fn sift_segw_begin(
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    positions: bool,
    budget: usize,
) -> *mut CSiftSegmentWriter {
    let mut w = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_segw_begin(SiftRsR3SegwBeginArgs {
                wt,
                seg_gen,
                rf: ref_p,
                mcxt,
                positions,
                budget,
                out_w: &mut w,
                err: eb,
            })
        })
    };
    w
}
pub unsafe fn sift_segw_fields(w: *mut CSiftSegmentWriter, nfields: c_int) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_fields(w, nfields, eb)) };
}
pub unsafe fn sift_segw_attrs(w: *mut CSiftSegmentWriter, src: *const CSiftAttrSrc) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_attrs(w, src, eb)) };
}
pub unsafe fn sift_segw_captured_attrs(w: *mut CSiftSegmentWriter, layout: u16) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_captured_attrs(w, layout, eb)) };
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
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_segw_add_docs_attrs(SiftRsR3SegwAddDocsAttrsArgs {
                w,
                keys,
                dl,
                fdl,
                values,
                nulls,
                n,
                err: eb,
            })
        })
    };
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
    unsafe { checked_call(|eb| sift_rs_r3_segw_finish_docs(&mut *w, eb)) };
}
pub unsafe extern "C" fn sift_segw_begin_term(
    w: *mut CSiftSegmentWriter,
    term: *const c_char,
    len: c_int,
) -> *mut SiftPostingWriter {
    let mut pw = ptr::null_mut();
    unsafe {
        checked_call(|eb| sift_rs_r3_segw_begin_term(w, term.cast::<u8>(), len, &mut pw, eb))
    };
    pw.cast()
}
pub unsafe extern "C" fn sift_segw_end_term(w: *mut CSiftSegmentWriter) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_end_term(w, eb)) };
}
pub unsafe fn sift_segw_begin_range(
    post: *mut sift_pg_base::abi::engine::CStreamWriter,
    ent: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    f21: bool,
) -> *mut CSiftSegmentWriter {
    let mut w = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_segw_begin_range(SiftRsR3SegwBeginRangeArgs {
                post,
                ent,
                emit: None,
                emit_arg: ptr::null_mut(),
                rf: ref_p,
                mcxt,
                f21,
                out_w: &mut w,
                err: eb,
            })
        })
    };
    w
}
pub unsafe fn sift_segw_begin_emit(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    emit: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    arg: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    f21: bool,
) -> *mut CSiftSegmentWriter {
    let mut w = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_segw_begin_range(SiftRsR3SegwBeginRangeArgs {
                post: sw,
                ent: ptr::null_mut(),
                emit,
                emit_arg: arg,
                rf: ref_p,
                mcxt,
                f21,
                out_w: &mut w,
                err: eb,
            })
        })
    };
    w
}
pub unsafe fn sift_segw_receive_term(
    w: *mut CSiftSegmentWriter,
    term: *const c_char,
    len: c_int,
    info: &mut SiftTermInfo,
    read_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
) {
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_segw_receive_term(w, term.cast::<u8>(), len, info, read_cb, arg, eb)
        })
    };
}
pub unsafe fn sift_segw_adopt_fst(
    w: *mut CSiftSegmentWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
    estimate: u64,
) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_adopt_fst(w, sp, estimate, eb)) };
}
pub unsafe fn sift_segw_range_entry(
    ent: *mut c_void,
    term: *mut c_char,
    info: &mut SiftTermInfo,
) -> c_int {
    unsafe {
        let mut len: c_int = 0;
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_r3_segw_range_entry(ent, term.cast::<u8>(), info, &mut len, &mut eb);
        check_r3(st, &eb);
        len
    }
}
pub unsafe fn sift_segw_adopt_range(
    w: *mut CSiftSegmentWriter,
    post: *mut c_void,
    ent: *mut c_void,
    nterms: u64,
    ref_p: *const CSiftScoreRef,
) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_adopt_range(w, post, ent, nterms, ref_p, eb)) };
}
pub unsafe extern "C" fn sift_segw_finish(w: *mut CSiftSegmentWriter, entry: *mut SiftSegEntry) {
    unsafe { checked_call(|eb| sift_rs_r3_segw_finish(w, entry, eb)) };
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
    let mut dm = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_docmap(&mut *seg, &mut dm, eb)) };
    dm
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loaded(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    let mut dm = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_loaded(&mut *seg, &*dc, &mut dm, eb)) };
    dm
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn indexed(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    let mut dm = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_indexed(seg, &*dc, &mut dm, eb)) };
    dm
}
pub unsafe extern "C" fn sift_seg_docs_next(
    seg: *mut CSiftSegment,
    sb: u32,
    dc: *mut CSiftDocChunk,
) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_docs_next(seg, sb, dc, &mut ok, eb)) };
    ok
}
pub unsafe fn sift_seg_docs(seg: *mut CSiftSegment, sb: u32, dc: &mut CSiftDocChunk) -> bool {
    unsafe { sift_seg_docs_next(seg, sb, dc) && (*dc).sb == sb }
}
pub unsafe extern "C" fn sift_seg_sb_dirty(seg: *mut CSiftSegment, sb: u32) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_sb_dirty(&mut *seg, sb, &mut ok, eb)) };
    ok
}
pub unsafe extern "C" fn sift_seg_page(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    present: *mut u64,
    dl: *mut *const u16,
) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_page(seg, dc, page, present, dl, &mut ok, eb)) };
    ok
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
