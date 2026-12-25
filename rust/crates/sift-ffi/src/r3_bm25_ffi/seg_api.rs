//! Direct C-ABI entrypoints for BM25 segment writer and reader
//! (replaces `src/bm25/bridge/seg_ext.c` and writer/reader trampolines in `seg_host.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::SiftErrBuf;

use crate::bm25_engine::query_api::check_r3;
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::r3_bm25_ffi::seg_abi::{
    CDocMap, CSiftAttrBlock, CSiftAttrSrc, CSiftDocChunk, CSiftDocSBRef, CSiftScoreRef,
    CSiftSegment,
};
use crate::r3_bm25_ffi::segment::{
    sift_rs_r3_docmap, sift_rs_r3_docref, sift_rs_r3_expand_row, sift_rs_r3_index_sb,
    sift_rs_r3_indexed, sift_rs_r3_load_sb, sift_rs_r3_loaded, sift_rs_r3_seg_attr_ncols,
    sift_rs_r3_seg_block_attr, sift_rs_r3_seg_block_dl, sift_rs_r3_seg_block_field_dl,
    sift_rs_r3_seg_docs_next, sift_rs_r3_seg_field_sums, sift_rs_r3_seg_nfields,
    sift_rs_r3_seg_open, sift_rs_r3_seg_page, sift_rs_r3_seg_sb_dirty,
};
use crate::r3_bm25_ffi::writer::{
    CSiftSegmentWriter, sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_adopt_fst,
    sift_rs_r3_segw_adopt_range, sift_rs_r3_segw_attrs, sift_rs_r3_segw_begin,
    sift_rs_r3_segw_begin_range, sift_rs_r3_segw_begin_term, sift_rs_r3_segw_captured_attrs,
    sift_rs_r3_segw_end_term, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish,
    sift_rs_r3_segw_finish_docs, sift_rs_r3_segw_range_entry, sift_rs_r3_segw_receive_term,
};

/* ---- Segment Writer C-ABI entrypoints ---- */

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
    positions: bool,
    budget: usize,
) -> *mut CSiftSegmentWriter {
    let mut w: *mut CSiftSegmentWriter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe {
        sift_rs_r3_segw_begin(wt, seg_gen, ref_p, mcxt, positions, budget, &mut w, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    w
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_fields(w: *mut CSiftSegmentWriter, nfields: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_fields(w, nfields, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_attrs(w: *mut CSiftSegmentWriter, src: *const CSiftAttrSrc) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_attrs(w, src, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_captured_attrs(w: *mut CSiftSegmentWriter, layout: u16) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_captured_attrs(w, layout, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_add_docs_attrs(
    w: *mut CSiftSegmentWriter,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    values: *const i64,
    nulls: *const u8,
    n: c_int,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_add_docs_attrs(w, keys, dl, fdl, values, nulls, n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_add_docs(
    w: *mut CSiftSegmentWriter,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    n: c_int,
) {
    // SAFETY: delegates to `sift_segw_add_docs_attrs`.
    unsafe { sift_segw_add_docs_attrs(w, keys, dl, fdl, ptr::null(), ptr::null(), n) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_finish_docs(w: *mut CSiftSegmentWriter) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_finish_docs(w, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_begin_term(
    w: *mut CSiftSegmentWriter,
    term: *const c_char,
    len: c_int,
) -> *mut c_void {
    let mut pw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_begin_term(w, term.cast::<u8>(), len, &mut pw, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    pw
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_end_term(w: *mut CSiftSegmentWriter) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_end_term(w, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_begin_range(
    post: *mut c_void,
    ent: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
    f21: bool,
) -> *mut CSiftSegmentWriter {
    let mut w: *mut CSiftSegmentWriter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe {
        sift_rs_r3_segw_begin_range(
            post,
            ent,
            None,
            ptr::null_mut(),
            ref_p,
            mcxt,
            f21,
            &mut w,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    w
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_begin_emit(
    sw: *mut c_void,
    emit: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    arg: *mut c_void,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
    f21: bool,
) -> *mut CSiftSegmentWriter {
    let mut w: *mut CSiftSegmentWriter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe {
        sift_rs_r3_segw_begin_range(
            sw,
            ptr::null_mut(),
            emit,
            arg,
            ref_p,
            mcxt,
            f21,
            &mut w,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    w
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_receive_term(
    w: *mut CSiftSegmentWriter,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
    read_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe {
        sift_rs_r3_segw_receive_term(w, term.cast::<u8>(), len, info, read_cb, arg, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_adopt_fst(
    w: *mut CSiftSegmentWriter,
    sp: *mut c_void,
    estimate: u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_adopt_fst(w, sp, estimate, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_range_entry(
    ent: *mut c_void,
    term: *mut c_char,
    info: *mut SiftTermInfo,
) -> c_int {
    let mut len: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st =
        unsafe { sift_rs_r3_segw_range_entry(ent, term.cast::<u8>(), info, &mut len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    len
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_adopt_range(
    w: *mut CSiftSegmentWriter,
    post: *mut c_void,
    ent: *mut c_void,
    nterms: u64,
    ref_p: *const CSiftScoreRef,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_adopt_range(w, post, ent, nterms, ref_p, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_finish(w: *mut CSiftSegmentWriter, entry: *mut SiftSegEntry) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust writer.
    let st = unsafe { sift_rs_r3_segw_finish(w, entry, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/* ---- Segment Reader & DocMap C-ABI entrypoints ---- */

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_open(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
) -> *mut CSiftSegment {
    let mut seg: *mut CSiftSegment = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust segment opener.
    let st = unsafe { sift_rs_r3_seg_open(index, entry, mcxt, false, &mut seg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    seg
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_open_once(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
) -> *mut CSiftSegment {
    let mut seg: *mut CSiftSegment = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust segment opener.
    let st = unsafe { sift_rs_r3_seg_open(index, entry, mcxt, true, &mut seg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    seg
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn docmap(seg: *mut CSiftSegment) -> *mut CDocMap {
    let mut dm: *mut CDocMap = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust docmap loader.
    let st = unsafe { sift_rs_r3_docmap(seg, &mut dm, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    dm
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn index_sb(seg: *mut CSiftSegment, dm: *mut CDocMap) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust docmap indexer.
    let st = unsafe { sift_rs_r3_index_sb(seg, dm, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_sb(seg: *mut CSiftSegment, dm: *mut CDocMap, i: i64) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust docmap loader.
    let st = unsafe { sift_rs_r3_load_sb(seg, dm, i, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn docref(seg: *mut CSiftSegment, dm: *mut CDocMap, i: u32) -> CSiftDocSBRef {
    let mut r = CSiftDocSBRef::default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust docref.
    let st = unsafe { sift_rs_r3_docref(seg, dm, i, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loaded(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    let mut dm: *mut CDocMap = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust docmap loader.
    let st = unsafe { sift_rs_r3_loaded(seg, dc, &mut dm, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    dm
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn indexed(seg: *mut CSiftSegment, dc: *const CSiftDocChunk) -> *mut CDocMap {
    let mut dm: *mut CDocMap = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust docmap indexer.
    let st = unsafe { sift_rs_r3_indexed(seg, dc, &mut dm, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    dm
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn expand_row(dm: *mut CDocMap, page: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust row expander.
    let st = unsafe { sift_rs_r3_expand_row(dm, page, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_docs_next(
    seg: *mut CSiftSegment,
    sb: u32,
    dc: *mut CSiftDocChunk,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust segment doc iterator.
    let st = unsafe { sift_rs_r3_seg_docs_next(seg, sb, dc, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_docs(
    seg: *mut CSiftSegment,
    sb: u32,
    dc: *mut CSiftDocChunk,
) -> bool {
    // SAFETY: checks exact SB match.
    unsafe { sift_seg_docs_next(seg, sb, dc) && (*dc).sb == sb }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_sb_dirty(seg: *mut CSiftSegment, sb: u32) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust dirty probe.
    let st = unsafe { sift_rs_r3_seg_sb_dirty(seg, sb, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_page(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    present: *mut u64,
    dl: *mut *const u16,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust page accessor.
    let st = unsafe { sift_rs_r3_seg_page(seg, dc, page, present, dl, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_block_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    block: c_int,
    want: u32,
    rows: *mut *const u16,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust block dl reader.
    let st = unsafe { sift_rs_r3_seg_block_dl(seg, dc, block, want, rows, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_nfields(seg: *mut CSiftSegment) -> c_int {
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust nfields query.
    let st = unsafe { sift_rs_r3_seg_nfields(seg, &mut n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_field_sums(seg: *mut CSiftSegment, sum_dl: *mut u64) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust field sums reader.
    let st = unsafe { sift_rs_r3_seg_field_sums(seg, sum_dl, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_block_field_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    block: c_int,
    want: u32,
    f: c_int,
    rows: *mut *const u16,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust block field dl reader.
    let st = unsafe { sift_rs_r3_seg_block_field_dl(seg, dc, block, want, f, rows, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_attr_ncols(seg: *mut CSiftSegment) -> c_int {
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust attr ncols query.
    let st = unsafe { sift_rs_r3_seg_attr_ncols(seg, &mut n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_block_attr(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    block: c_int,
    want: u32,
    col: c_int,
    out: *mut CSiftAttrBlock,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust block attr reader.
    let st = unsafe { sift_rs_r3_seg_block_attr(seg, dc, block, want, col, out, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}
