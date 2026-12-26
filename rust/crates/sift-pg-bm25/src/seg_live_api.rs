//! Direct C-ABI entrypoints for BM25 segment liveness, doccache, and livestream
//! (split from `seg_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::host::host_alloc_cur_pair;
use crate::liveness::{
    sift_rs_r3_count_dead, sift_rs_r3_live2_rows, sift_rs_r3_seg_delete_key,
    sift_rs_r3_seg_live_docs, sift_rs_r3_seg_live_mask, sift_rs_r3_seg_live_rank,
    sift_rs_r3_seg_live_rows, sift_rs_r3_seg_lookup, sift_rs_r3_seg_page_live,
};
use crate::livestream::{
    sift_rs_r3_seg_cursor, sift_rs_r3_seg_cursor_doc, sift_rs_r3_seg_readers, sift_rs_r3_seg_stream,
};
use crate::query_api::check_r3;
use crate::seg_abi::{CSiftDocChunk, CSiftLive2HeaderData, CSiftSegSink, CSiftSegment};
use crate::seg_api::sift_seg_docs_next;
use crate::{SiftCur, SiftTermInfo, swar_pc64};
use sift_pg_core::bm25_simd::SiftGrp;

use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};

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
pub unsafe fn live2_rows(seg: *mut CSiftSegment, sb: u32) -> *const SiftGrp {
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
pub unsafe fn sift_seg_live_rows(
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
pub unsafe fn sift_seg_lookup(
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
pub unsafe fn count_dead(seg: *mut CSiftSegment, h: *const CSiftLive2HeaderData, dead: *mut u32) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust dead counter.
    let st = unsafe { sift_rs_r3_count_dead(seg, h, dead, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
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
pub unsafe fn sift_seg_readers(budget: usize, depth: c_int) -> *mut c_void {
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
