//! Direct C-ABI entrypoints for BM25 segment liveness, doccache, and livestream
//! (split from `seg_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::{SiftCur, SiftTermInfo, swar_pc64};
use crate::r3_bm25_ffi::host::host_alloc_cur_pair;
use crate::r3_bm25_ffi::liveness::{
    sift_rs_r3_count_dead, sift_rs_r3_live2, sift_rs_r3_live2_rows, sift_rs_r3_seg_bulkdelete,
    sift_rs_r3_seg_delete_key, sift_rs_r3_seg_live_docs, sift_rs_r3_seg_live_mask,
    sift_rs_r3_seg_live_rank, sift_rs_r3_seg_live_rows, sift_rs_r3_seg_live_totals,
    sift_rs_r3_seg_lookup, sift_rs_r3_seg_page_live, sift_rs_r3_seg_page_mask_live,
    sift_rs_r3_seg_refresh_dead,
};
use crate::r3_bm25_ffi::livestream::{
    sift_rs_r3_doccache_init, sift_rs_r3_sbdocs_get, sift_rs_r3_sbdocs_raw, sift_rs_r3_seg_cursor,
    sift_rs_r3_seg_cursor_doc, sift_rs_r3_seg_cursor_posting, sift_rs_r3_seg_cursor_term,
    sift_rs_r3_seg_live_stats, sift_rs_r3_seg_readers, sift_rs_r3_seg_stream,
};
use crate::r3_bm25_ffi::seg_abi::{
    CDocCache, CDocSet, CItemPointerData, CLive2, CSBDocs, CSiftDocChunk, CSiftLive2HeaderData,
    CSiftScoreRef, CSiftSegSink, CSiftSegment,
};
use crate::r3_bm25_ffi::seg_api::sift_seg_docs_next;

const SIFT_CUR_BUF: usize = 32768;
const SIFT_SIMD_ALIGN: usize = 64;

use crate::r3_bm25_ffi::host_ops::io_ops::r3_host_bulkdelete_stats_add;

#[repr(C)]
struct LiveCur {
    c: SiftCur,
    seg: *mut CSiftSegment,
}

unsafe extern "C" fn live_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    // SAFETY: advances segment live cursor to next SB >= `target` with live rows.
    unsafe {
        let seg = (*c.cast::<LiveCur>()).seg;
        if (*c).state == 2 {
            return ptr::null();
        }
        if (*c).state == 1 && (*c).g.gid >= target {
            return &raw const (*c).g;
        }
        let mut legacy = MaybeUninit::<SiftGrp>::zeroed().assume_init();
        let mut dc = MaybeUninit::<CSiftDocChunk>::zeroed().assume_init();
        let mut sb = target.max((*(*seg).hdr).sb_lo);
        while sift_seg_docs_next(seg, sb, &mut dc) {
            let g = sift_seg_live_rows(seg, dc.sb, &mut legacy);
            if !g.is_null() {
                let len = (swar_pc64((*g).pages[0])
                    + swar_pc64((*g).pages[1])
                    + swar_pc64((*g).pages[2])
                    + swar_pc64((*g).pages[3])) as usize;
                (*c).g = *g;
                let nbytes = len * ((*g).w as usize);
                ptr::copy_nonoverlapping((*g).off, (*c).buf, nbytes);
                (*c).g.off = (*c).buf;
                (*c).state = 1;
                return &raw const (*c).g;
            }
            sb = dc.sb.wrapping_add(1);
        }
        (*c).state = 2;
        ptr::null()
    }
}

pub(crate) unsafe fn seg_live_cursor_new_rs(
    seg: *mut CSiftSegment,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `LiveCur` and aligned decode buffer in `cx`.
    unsafe {
        let (lc, buf) = match host_alloc_cur_pair::<LiveCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, err)
        {
            Ok(pair) => pair,
            Err(st) => return st,
        };
        (*lc).c.seek = Some(live_seek);
        (*lc).c.buf = buf;
        (*lc).c.ub1 = 255;
        (*lc).c.u.op.est = (*(*seg).hdr).ndocs;
        (*lc).seg = seg;
        *out = (&raw mut (*lc).c).cast();
        SiftStatus::Ok
    }
}

/* ---- Liveness & Livestream C-ABI entrypoints ---- */

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn live2(seg: *mut CSiftSegment) -> *mut CLive2 {
    let mut l2: *mut CLive2 = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live2 loader.
    let st = unsafe { sift_rs_r3_live2(seg, &mut l2, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    l2
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn live2_rows(seg: *mut CSiftSegment, sb: u32) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live2 rows loader.
    let st = unsafe { sift_rs_r3_live2_rows(seg, sb, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    g
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_page_mask_live(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    mask: *mut u64,
) -> c_int {
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust liveness filter.
    let st = unsafe { sift_rs_r3_seg_page_mask_live(seg, dc, page, mask, &mut n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_rows(
    seg: *mut CSiftSegment,
    sb: u32,
    legacy: *mut SiftGrp,
) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live rows.
    let st = unsafe { sift_rs_r3_seg_live_rows(seg, sb, legacy, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    g
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_mask(
    seg: *mut CSiftSegment,
    sb: u32,
    page: c_int,
    mask: *mut u64,
) -> c_int {
    let mut n: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live mask.
    let st = unsafe { sift_rs_r3_seg_live_mask(seg, sb, page, mask, &mut n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_page_live(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    live: *mut u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust page live reader.
    let st = unsafe { sift_rs_r3_seg_page_live(seg, dc, page, live, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_lookup(
    seg: *mut CSiftSegment,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust segment term lookup.
    let st = unsafe { sift_rs_r3_seg_lookup(seg, term.cast::<u8>(), len, info, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_totals(
    seg: *mut CSiftSegment,
    ndocs: *mut u64,
    sum_dl: *mut u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live totals.
    let st = unsafe { sift_rs_r3_seg_live_totals(seg, ndocs, sum_dl, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_rank(seg: *mut CSiftSegment, key: u64) -> i64 {
    let mut r: i64 = -1;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live rank.
    let st = unsafe { sift_rs_r3_seg_live_rank(seg, key, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_delete_key(seg: *mut CSiftSegment, key: u64) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust key deletion.
    let st = unsafe { sift_rs_r3_seg_delete_key(seg, key, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn count_dead(
    seg: *mut CSiftSegment,
    h: *const CSiftLive2HeaderData,
    dead: *mut u32,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust dead counter.
    let st = unsafe { sift_rs_r3_count_dead(seg, h, dead, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_refresh_dead(
    seg: *mut CSiftSegment,
    ref_p: *const CSiftScoreRef,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust dead refresher.
    let st = unsafe { sift_rs_r3_seg_refresh_dead(seg, ref_p, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_bulkdelete(
    seg: *mut CSiftSegment,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut c_void,
) -> i64 {
    let mut rem: i64 = 0;
    let mut kept: i64 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust bulkdelete and updates PG `IndexBulkDeleteResult`.
    let st = unsafe { sift_rs_r3_seg_bulkdelete(seg, cb, cbstate, &mut rem, &mut kept, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    // SAFETY: `stats` is valid `IndexBulkDeleteResult`.
    unsafe { r3_host_bulkdelete_stats_add(stats, kept, rem) };
    rem
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_docs(seg: *mut CSiftSegment) -> u64 {
    let mut n: u64 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust live docs count.
    let st = unsafe { sift_rs_r3_seg_live_docs(seg, &mut n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn doccache_init(
    dc: *mut CDocCache,
    seg: *mut CSiftSegment,
    mcxt: *mut c_void,
    budget: usize,
    shared: *mut CDocSet,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust doccache init.
    let st = unsafe { sift_rs_r3_doccache_init(dc, seg, mcxt, budget, shared, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sbdocs_get(dc: *mut CDocCache, sb: u32) -> *mut CSBDocs {
    let mut e: *mut CSBDocs = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust sbdocs_get.
    let st = unsafe { sift_rs_r3_sbdocs_get(dc, sb, &mut e, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    e
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sbdocs_raw(
    dc: *mut CDocCache,
    e: *const CSBDocs,
    key: u64,
    slot: *mut u32,
) -> u16 {
    let mut dl: u16 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust sbdocs_raw.
    let st = unsafe { sift_rs_r3_sbdocs_raw(dc, e, key, slot, &mut dl, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    dl
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_readers(budget: usize, depth: c_int) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_readers.
    let st = unsafe { sift_rs_r3_seg_readers(budget, depth, (&raw mut p).cast(), &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    p
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_stream(
    seg: *mut CSiftSegment,
    budget: usize,
    sink: *const CSiftSegSink,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_stream.
    let st = unsafe { sift_rs_r3_seg_stream(seg, budget, sink, arg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor(
    seg: *mut CSiftSegment,
    pool: *mut c_void,
    lo: *const c_char,
    lolen: c_int,
) -> *mut c_void {
    let mut c: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_cursor.
    let st = unsafe {
        sift_rs_r3_seg_cursor(
            seg,
            pool.cast(),
            lo.cast::<u8>(),
            lolen,
            (&raw mut c).cast(),
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    c
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor_doc(
    c: *mut c_void,
    key: *mut u64,
    dl: *mut u16,
    fdl: *mut *const u16,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_cursor_doc.
    let st = unsafe { sift_rs_r3_seg_cursor_doc(c.cast(), key, dl, fdl, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor_term(
    c: *mut c_void,
    term: *mut *const c_char,
    len: *mut c_int,
    info: *mut SiftTermInfo,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_cursor_term.
    let st =
        unsafe { sift_rs_r3_seg_cursor_term(c.cast(), term.cast(), len, info, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor_posting(
    c: *mut c_void,
    key: *mut u64,
    tf: *mut u8,
    dl: *mut u16,
    rec: *mut *const u8,
    len: *mut u32,
) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_cursor_posting.
    let st =
        unsafe { sift_rs_r3_seg_cursor_posting(c.cast(), key, tf, dl, rec, len, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_stats(
    seg: *mut CSiftSegment,
    ndocs: *mut u64,
    sum_dl: *mut u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust seg_live_stats.
    let st = unsafe { sift_rs_r3_seg_live_stats(seg, ndocs, sum_dl, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}
