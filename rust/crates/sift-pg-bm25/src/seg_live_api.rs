use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::host::host_alloc_cur_pair;
use crate::liveness::{
    sift_rs_r3_count_dead, sift_rs_r3_seg_delete_key, sift_rs_r3_seg_live_docs,
    sift_rs_r3_seg_live_mask, sift_rs_r3_seg_live_rank, sift_rs_r3_seg_live_rows,
    sift_rs_r3_seg_lookup, sift_rs_r3_seg_page_live,
};
use crate::livestream::{
    sift_rs_r3_seg_cursor, sift_rs_r3_seg_cursor_doc, sift_rs_r3_seg_readers, sift_rs_r3_seg_stream,
};
use crate::query_api::checked_call;
use crate::seg_abi::{CSiftDocChunk, CSiftLive2HeaderData, CSiftSegSink, CSiftSegment};
use crate::seg_api::sift_seg_docs_next;
use crate::{SiftCur, SiftTermInfo, swar_pc64};
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_core::bm25::simd::SiftGrp;
#[repr(C)]
struct LiveCur {
    c: SiftCur,
    seg: *mut CSiftSegment,
}
unsafe extern "C" fn live_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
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
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
pub unsafe fn sift_seg_live_rows(
    seg: *mut CSiftSegment,
    sb: u32,
    legacy: &mut SiftGrp,
) -> *const SiftGrp {
    let mut g = ptr::null();
    unsafe { checked_call(|eb| sift_rs_r3_seg_live_rows(seg, sb, legacy, &mut g, eb)) };
    g
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_mask(
    seg: *mut CSiftSegment,
    sb: u32,
    page: c_int,
    mask: *mut u64,
) -> c_int {
    let mut n: c_int = 0;
    unsafe { checked_call(|eb| sift_rs_r3_seg_live_mask(seg, sb, page, mask, &mut n, eb)) };
    n
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_page_live(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    live: *mut u64,
) {
    unsafe { checked_call(|eb| sift_rs_r3_seg_page_live(seg, dc, page, live, eb)) };
}
pub unsafe fn sift_seg_lookup(
    seg: *mut CSiftSegment,
    term: *const c_char,
    len: c_int,
    info: &mut SiftTermInfo,
) -> bool {
    let mut ok = false;
    unsafe {
        checked_call(|eb| sift_rs_r3_seg_lookup(seg, term.cast::<u8>(), len, info, &mut ok, eb))
    };
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_rank(seg: *mut CSiftSegment, key: u64) -> i64 {
    let mut r = -1i64;
    unsafe { checked_call(|eb| sift_rs_r3_seg_live_rank(seg, key, &mut r, eb)) };
    r
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_delete_key(seg: *mut CSiftSegment, key: u64) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_delete_key(seg, key, &mut ok, eb)) };
    ok
}
pub unsafe fn count_dead(seg: *mut CSiftSegment, h: *const CSiftLive2HeaderData, dead: *mut u32) {
    unsafe { checked_call(|eb| sift_rs_r3_count_dead(seg, h, dead, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_live_docs(seg: *mut CSiftSegment) -> u64 {
    let mut n = 0u64;
    unsafe { checked_call(|eb| sift_rs_r3_seg_live_docs(seg, &mut n, eb)) };
    n
}
pub unsafe fn sift_seg_readers(budget: usize, depth: c_int) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_seg_readers(budget, depth, (&raw mut p).cast(), eb)) };
    p
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_stream(
    seg: *mut CSiftSegment,
    budget: usize,
    sink: *const CSiftSegSink,
    arg: *mut c_void,
) {
    unsafe { checked_call(|eb| sift_rs_r3_seg_stream(seg, budget, sink, arg, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor(
    seg: *mut CSiftSegment,
    pool: *mut c_void,
    lo: *const c_char,
    lolen: c_int,
) -> *mut c_void {
    let mut c: *mut c_void = ptr::null_mut();
    unsafe {
        checked_call(|eb| {
            sift_rs_r3_seg_cursor(
                seg,
                pool.cast(),
                lo.cast::<u8>(),
                lolen,
                (&raw mut c).cast(),
                eb,
            )
        })
    };
    c
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor_doc(
    c: *mut c_void,
    key: *mut u64,
    dl: *mut u16,
    fdl: *mut *const u16,
) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_cursor_doc(c.cast(), key, dl, fdl, &mut ok, eb)) };
    ok
}
