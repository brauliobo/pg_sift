use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::dispatch::seg::seg_sink_term;
use crate::host::{alloc_cur_pair, unwrap_or_raise};
use crate::liveness::{
    seg_live_mask_rs, seg_live_rank_rs, seg_live_rows_rs, seg_lookup_rs, seg_page_live_rs, sift_rs_r3_count_dead,
    sift_rs_r3_seg_delete_key, sift_rs_r3_seg_live_docs,
};
use crate::livestream::{
    sift_rs_r3_seg_cursor, sift_rs_r3_seg_cursor_doc, sift_rs_r3_seg_readers, sift_rs_r3_seg_stream,
};
use crate::query_api::checked_call;
use crate::seg_abi::{CSiftDocChunk, CSiftLive2HeaderData, CSiftSegSink, CSiftSegment};
use crate::seg_api::sift_seg_docs_next;
use crate::{SiftCur, SiftTermInfo, swar_pc64};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftSegCursor, SiftSegReaders};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
#[repr(C)]
struct LiveCur {
    c: SiftCur,
    seg: *mut CSiftSegment,
}
unsafe extern "C" fn live_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    sift_pg_base::ffi_catch_keep!(core::ptr::null(), {
        unsafe {
            let lc = &mut *c.cast::<LiveCur>();
            if lc.c.state == 2 {
                return ptr::null();
            }
            if lc.c.state == 1 && lc.c.g.gid >= target {
                return &raw const lc.c.g;
            }
            let seg = lc.seg;
            let mut legacy = SiftGrp::default();
            let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
            let mut sb = target.max((&*(&*seg).hdr).sb_lo);
            while sift_seg_docs_next(seg, sb, &mut dc) {
                let g_ptr = sift_seg_live_rows(&mut *seg, dc.sb, &mut legacy);
                if !g_ptr.is_null() {
                    let g = &*g_ptr;
                    let len =
                        (swar_pc64(g.pages[0]) + swar_pc64(g.pages[1]) + swar_pc64(g.pages[2]) + swar_pc64(g.pages[3]))
                            as usize;
                    lc.c.g = *g;
                    let nbytes = len * (g.w as usize);
                    sift_pg_base::guard::copy_opt(g.off, lc.c.buf, nbytes);
                    lc.c.g.off = lc.c.buf;
                    lc.c.state = 1;
                    return &raw const lc.c.g;
                }
                sb = dc.sb.wrapping_add(1);
            }
            lc.c.state = 2;
            ptr::null()
        }
    })
}
pub(crate) unsafe fn seg_live_cursor_new_rs(
    seg: *mut CSiftSegment,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut SiftCur, sift_host::SiftError> {
    unsafe {
        let (lc, buf) = alloc_cur_pair::<LiveCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
        let lc = &mut *lc;
        lc.c.seek = Some(live_seek);
        lc.c.buf = buf;
        lc.c.ub1 = 255;
        lc.c.u.op.est = (&*(&*seg).hdr).ndocs;
        lc.seg = seg;
        Ok(&raw mut lc.c)
    }
}
/* ---- Liveness & Livestream C-ABI entrypoints ---- */
pub unsafe fn sift_seg_live_rows(seg: &mut CSiftSegment, sb: u32, legacy: &mut SiftGrp) -> *const SiftGrp {
    unwrap_or_raise(unsafe { seg_live_rows_rs(seg, sb, legacy) })
}
pub unsafe extern "C" fn sift_seg_live_mask(seg: *mut CSiftSegment, sb: u32, page: c_int, mask: *mut u64) -> c_int {
    unwrap_or_raise(unsafe { seg_live_mask_rs(&mut *seg, sb, page, mask) })
}
pub unsafe extern "C" fn sift_seg_page_live(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    live: *mut u64,
) {
    unwrap_or_raise(unsafe { seg_page_live_rs(&mut *seg, &*dc, page as usize, live) });
}
pub unsafe fn sift_seg_lookup(
    seg: *mut CSiftSegment,
    term: *const c_char,
    len: c_int,
    info: &mut SiftTermInfo,
) -> bool {
    unwrap_or_raise(unsafe { seg_lookup_rs(&mut *seg, term.cast::<u8>(), len, info) })
}
pub unsafe extern "C" fn sift_seg_live_rank(seg: *mut CSiftSegment, key: u64) -> i64 {
    unwrap_or_raise(unsafe { seg_live_rank_rs(&mut *seg, key) })
}
pub unsafe extern "C" fn sift_seg_delete_key(seg: *mut CSiftSegment, key: u64) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_delete_key(seg, key, &mut ok, eb)) };
    ok
}
pub unsafe fn count_dead(seg: *mut CSiftSegment, h: *const CSiftLive2HeaderData, dead: *mut u32) {
    unsafe { checked_call(|eb| sift_rs_r3_count_dead(&mut *seg, &*h, dead, eb)) };
}
pub unsafe extern "C" fn sift_seg_live_docs(seg: *mut CSiftSegment) -> u64 {
    let mut n = 0u64;
    unsafe { checked_call(|eb| sift_rs_r3_seg_live_docs(seg, &mut n, eb)) };
    n
}
pub unsafe fn sift_seg_readers(budget: usize, depth: c_int) -> *mut c_void {
    let mut p: *mut c_void = core::ptr::null_mut();
    unsafe { checked_call(|eb| sift_rs_r3_seg_readers(budget, depth, (&raw mut p).cast(), eb)) };
    p
}
pub unsafe extern "C" fn sift_seg_stream(
    seg: *mut CSiftSegment,
    budget: usize,
    sink: *const CSiftSegSink,
    arg: *mut c_void,
) {
    unsafe { checked_call(|eb| sift_rs_r3_seg_stream(seg, budget, sink, arg, eb)) };
}
/// Shows every term of the segment, in order, to the `term` function of the sink.
///
/// # Safety
/// `seg` must be an open segment, `sink` have a `term` function, and `arg` be what it expects.
pub unsafe extern "C" fn sift_seg_terms(seg: *mut CSiftSegment, sink: *const CSiftSegSink, arg: *mut c_void) {
    // SAFETY: as above; `scan` and `seg_sink_term` return the errors that the function raises.
    let scanned = unsafe {
        (*sink).term.map_or(Ok(()), |show| {
            (*seg).dict_mut().scan(None, None, |term, info| {
                seg_sink_term(show, arg, term.as_ptr(), term.len() as c_int, info).map(|()| true)
            })
        })
    };
    unwrap_or_raise(scanned);
}
pub unsafe extern "C" fn sift_seg_cursor(
    seg: *mut CSiftSegment,
    pool: *mut SiftSegReaders,
    lo: *const c_char,
    lolen: c_int,
) -> *mut SiftSegCursor {
    let mut c: *mut SiftSegCursor = core::ptr::null_mut();
    unsafe {
        checked_call(|eb| sift_rs_r3_seg_cursor(seg, pool.cast(), lo.cast::<u8>(), lolen, (&raw mut c).cast(), eb))
    };
    c
}
pub unsafe extern "C" fn sift_seg_cursor_doc(
    c: *mut SiftSegCursor,
    key: *mut u64,
    dl: *mut u16,
    fdl: *mut *const u16,
) -> bool {
    let mut ok = false;
    unsafe { checked_call(|eb| sift_rs_r3_seg_cursor_doc(c.cast(), key, dl, fdl, &mut ok, eb)) };
    ok
}
