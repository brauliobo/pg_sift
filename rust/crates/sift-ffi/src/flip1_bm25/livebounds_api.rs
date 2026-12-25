//! Direct C-ABI entrypoints for BM25 live bounds and per-field document lengths
//! (replaces `src/bm25/bridge/livebounds_fielddl.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::tf_ops::CGroupBounds;

use crate::bm25_engine::bmw128::{SiftLive2BoundEntryC, sift_rs_live2_apply_bounds};
use crate::bm25_engine::query_api::check_r3;
use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::bitmap_api::{cur_seek as sift_seek, sift_cur_peek_gid};
use crate::flip1_bm25::deadkeys::sift_bm25_row_max_bound;
use crate::flip1_bm25::dict_api::CSiftDict;
use crate::flip1_bm25::dict_read_api::sift_dict_scan;
use crate::flip1_bm25::fielddl_api::sift_seg_field_avgdl_ref;
use crate::flip1_bm25::livebounds_walk::sift_rs_sb_dirty_blocks;
use crate::flip1_bm25::posting_api::{
    CSiftPostingCursor, sift_post_cursor, sift_post_open, sift_post_open_uncached,
    sift_post_window_bound, sift_post_window_seek,
};
use crate::flip1_bm25::posting_tf_api::{
    sift_post_block_tf, sift_post_bounds, sift_post_group_all_tf1,
};
use crate::flip1_bm25::walk_driver_ffi::{
    RsBoundSession, SiftLiveBoundsOps, sift_rs_lb_collect, sift_rs_lb_drain, sift_rs_lb_drop,
    sift_rs_lb_len, sift_rs_lb_term,
};
use crate::flip1_bm25::{SiftBm25, SiftCur, SiftTermInfo};
use crate::r3_bm25_ffi::host::{
    check_interrupts, host_mcxt_create_checked, r3_host_alloc, r3_host_check_interrupts,
    r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete, r3_host_mcxt_reset,
    r3_host_repalloc, rs_register_drop,
};
use crate::r3_bm25_ffi::liveness::{
    sift_rs_r3_live2, sift_rs_r3_live2_rows, sift_rs_r3_seg_page_mask_live,
};
use crate::r3_bm25_ffi::seg_abi::{
    CDocMap, CLive2, CSiftDocChunk, CSiftDocSBRef, CSiftLive, CSiftLive2HeaderData, CSiftScoreRef,
    CSiftSegment, SIFT_BLK_PAGES, SIFT_MAX_FIELDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY,
    SIFT_SEGFMT_LIVEROWS,
};
use crate::r3_bm25_ffi::segment::{
    sift_rs_r3_docmap, sift_rs_r3_docref, sift_rs_r3_index_sb, sift_rs_r3_load_sb,
    sift_rs_r3_seg_block_dl, sift_rs_r3_seg_block_field_dl, sift_rs_r3_seg_docs_next,
    sift_rs_r3_seg_nfields,
};

const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;
const SIFT_BLKS_PER_SB: usize = 16;
const SIFT_KERN_PAD: usize = 64;
const SIFT_TERM_INLINE: u8 = 0x02;
const SIFT_FIELD_BASE: u8 = 0x10;

/// C-ABI mirror of `SiftLive2BoundsHdr` in `src/core/f1/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2BoundsHdr {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}

#[cfg(not(feature = "host-embed"))]
pub(super) use crate::r3_bm25_ffi::host_ops::io_ops::r3_host_seg_index_nfields_pg;
pub(super) use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_budget_check_label, r3_host_live2_dead_fields, r3_seg_corrupt_msg, r3_seg_maint_budget,
    r3_seg_segcache_get, r3_seg_segcache_ready,
};
use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_live2_bounds_header, r3_host_live2_bounds_read, r3_seg_live_copy, r3_seg_live2_header,
    r3_seg_sr_release, r3_seg_sr_unlock,
};

#[inline]
unsafe fn r3_host_live2_set_bounds(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    entries: *const SiftLive2BoundEntryC,
    nout: u32,
    ndead: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::host_ops::io_ops::r3_host_live2_set_bounds(
            l,
            h,
            entries.cast(),
            nout,
            ndead,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn seg_live_of(seg: *const CSiftSegment) -> CSiftLive {
    // SAFETY: `seg` and `(*seg).hdr` are valid.
    unsafe {
        let h = &*(*seg).hdr;
        CSiftLive {
            index: (*seg).index,
            seg_gen: (*seg).entry.seg_gen,
            first: h.live_first,
            npages: h.live_npages,
            nsb: h.sb_hi.saturating_sub(h.sb_lo).saturating_add(1),
            nbits: h.ndocs,
        }
    }
}

#[inline]
const fn typealign8(v: u64) -> u64 {
    (v + 7) & !7
}

#[inline]
fn live2_dirty_start(h: &CSiftLive2HeaderData) -> u64 {
    h.reg_off - typealign8(u64::from(h.nsb).div_ceil(8))
}

#[inline]
fn is_field_term(first: u8, nfields: c_int) -> bool {
    nfields > 0 && first >= SIFT_FIELD_BASE && first < SIFT_FIELD_BASE + (nfields as u8)
}

#[inline]
pub(crate) unsafe fn seg_post_open_local(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    mcxt: *mut c_void,
) -> *mut CSiftPostingCursor {
    // SAFETY: `seg`, `info`, and `mcxt` are valid.
    unsafe {
        if (*seg).uncached {
            sift_post_open_uncached(&raw mut (*seg).sr, info, mcxt)
        } else {
            sift_post_open(&raw mut (*seg).sr, info, mcxt)
        }
    }
}

/* ---- 1. bm25/livebounds.c ---- */

/// Returns whether `seg` has persisted live bound overrides (`sift_seg_has_live_bounds`).
///
/// # Safety
/// `seg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_has_live_bounds(seg: *mut CSiftSegment) -> bool {
    // SAFETY: `seg` is valid.
    unsafe {
        if (*seg).fmt < SIFT_SEGFMT_LIVEROWS || ((*seg).entry.flags & SIFT_SEG_DIRTY) == 0 {
            return false;
        }
        let mut l2: *mut CLive2 = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_r3_live2(seg, &mut l2, &mut eb);
        check_r3(st, &eb);
        if !(*l2).bounds_loaded {
            let l = seg_live_of(seg);
            let mut n: u32 = 0;
            let st2 = r3_host_live2_bounds_read(
                &l,
                &raw const (*l2).h,
                &raw mut (*l2).bounds,
                (*seg).mcxt,
                &mut n,
                &mut eb,
            );
            check_r3(st2, &eb);
            (*l2).nbounds = n;
            (*l2).bounds_loaded = true;
        }
        (*l2).nbounds > 0
    }
}

/// Applies persisted live bound overrides (`sift_seg_apply_live_bounds`).
///
/// # Safety
/// `seg`, `disk`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_apply_live_bounds(
    seg: *mut CSiftSegment,
    post_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    // SAFETY: checks `sift_seg_has_live_bounds` and delegates to Rust binary-search applier.
    unsafe {
        if !sift_seg_has_live_bounds(seg) {
            return false;
        }
        let mut l2: *mut CLive2 = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_r3_live2(seg, &mut l2, &mut eb);
        check_r3(st, &eb);
        sift_rs_live2_apply_bounds(
            (*l2).bounds.cast::<SiftLive2BoundEntryC>(),
            (*l2).nbounds,
            post_off,
            sb,
            disk,
            out,
        )
    }
}

struct BoundScan {
    seg: *mut CSiftSegment,
    live: CSiftLive,
    h: CSiftLive2HeaderData,
    dm: *mut CDocMap,
    ref_s: CSiftScoreRef,
    nfields: c_int,
    cx: *mut c_void,
    termcx: *mut c_void,
    sess: *mut RsBoundSession,
    pc: *mut CSiftPostingCursor,
    cur: *mut SiftCur,
    gb: *const CGroupBounds,
    ngb: c_int,
    dc: CSiftDocChunk,
    bm: SiftBm25,
    blk_tf: *mut u8,
    tfcap: u32,
    dl: [*const u16; SIFT_BLK_PAGES],
    zero: [u16; SIFT_OFFMASK_WORDS * 64],
}

unsafe extern "C" fn lb_drop_void(p: *mut c_void) {
    // SAFETY: `p` was allocated by `sift_rs_lb_collect`.
    unsafe { sift_rs_lb_drop(p.cast::<RsBoundSession>()) };
}

unsafe fn sb_dirty_blocks_status(
    seg: *mut CSiftSegment,
    dm: *mut CDocMap,
    i: i64,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: loads SB `i`, compares live2 rows with docmap pagemask, counts dirty blocks.
    unsafe {
        let mut r = CSiftDocSBRef::default();
        let st1 = sift_rs_r3_docref(seg, dm, i as u32, &mut r, eb);
        if st1 != SiftStatus::Ok {
            return st1;
        }
        let sb = r.sb;
        let st2 = sift_rs_r3_load_sb(seg, dm, i, eb);
        if st2 != SiftStatus::Ok {
            return st2;
        }
        let st3 = sift_rs_r3_index_sb(seg, dm, eb);
        if st3 != SiftStatus::Ok {
            return st3;
        }
        let mut rows: *const SiftGrp = ptr::null();
        let st4 = sift_rs_r3_live2_rows(seg, sb, &mut rows, eb);
        if st4 != SiftStatus::Ok {
            return st4;
        }
        if rows.is_null() || (*rows).pages != (*dm).pagemask {
            let msg = format!("The live rows of SB {sb} are not those of its pages.\0");
            return r3_seg_corrupt_msg((*seg).index, (*seg).entry.seg_gen, msg.as_ptr().cast(), eb);
        }
        let mut has_row = [false; SIFT_SB_PAGES];
        for (p, hr) in has_row.iter_mut().enumerate() {
            *hr = !(*(*dm).ix).rows[p].is_null();
        }
        *out = sift_rs_sb_dirty_blocks(
            has_row.as_ptr(),
            (*(*dm).ix).maskidx.as_ptr(),
            (*dm).om,
            SIFT_SB_PAGES * SIFT_OFFMASK_WORDS,
            (*rows).off,
            ((*dm).np as usize) * ((*rows).w as usize),
            (*rows).w as usize,
        );
        SiftStatus::Ok
    }
}

unsafe extern "C" fn lb_docref_sb(
    c: *mut c_void,
    i: i64,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    let mut r = CSiftDocSBRef::default();
    // SAFETY: reads SB id at index `i`.
    unsafe {
        let st = sift_rs_r3_docref((*b).seg, (*b).dm, i as u32, &mut r, eb);
        if st == SiftStatus::Ok {
            *out = r.sb;
        }
        st
    }
}

unsafe extern "C" fn lb_read_dirty(
    c: *mut c_void,
    base: u64,
    dst: *mut u8,
    n: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: reads dirty bitmap slice from live2 run.
    unsafe {
        r3_seg_live_copy(
            &raw const (*b).live,
            live2_dirty_start(&(*b).h) + base,
            n,
            dst,
            eb,
        )
    }
}

unsafe extern "C" fn lb_sb_dirty(
    c: *mut c_void,
    i: i64,
    out: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: delegates to status helper.
    unsafe { sb_dirty_blocks_status((*b).seg, (*b).dm, i, out, eb) }
}

unsafe extern "C" fn lb_release_sr(c: *mut c_void) {
    let b = c.cast::<BoundScan>();
    // SAFETY: releases stream reader pins.
    unsafe { r3_seg_sr_release(&raw mut (*(*b).seg).sr) };
}

unsafe extern "C" fn lb_peek_gid(
    c: *mut c_void,
    sb: u32,
    out: *mut u32,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: direct Rust call to `sift_cur_peek_gid`.
    unsafe {
        *out = sift_cur_peek_gid((*b).cur, sb);
    }
    SiftStatus::Ok
}

unsafe extern "C" fn lb_lookup_disk(
    c: *mut c_void,
    gid: u32,
    wpos: *mut u32,
    out: *mut u8,
    ok: *mut bool,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: bisects resident `gb` or seeks streamed window bounds.
    unsafe {
        if !(*b).gb.is_null() {
            let mut lo: c_int = 0;
            let mut hi: c_int = (*b).ngb;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if (*(*b).gb.add(mid as usize)).gid < gid {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            *ok = lo < (*b).ngb && (*(*b).gb.add(lo as usize)).gid == gid;
            if *ok {
                ptr::copy_nonoverlapping(
                    (*(*b).gb.add(lo as usize)).blk_bound.as_ptr(),
                    out,
                    SIFT_BLKS_PER_SB,
                );
            }
        } else {
            *wpos = sift_post_window_seek((*b).pc, *wpos, gid);
            *ok = false;
            if *wpos < ((*b).ngb as u32) {
                let wb = sift_post_window_bound((*b).pc, *wpos);
                if (*wb).gid == gid {
                    ptr::copy_nonoverlapping((*wb).blk_bound.as_ptr(), out, SIFT_BLKS_PER_SB);
                    *ok = true;
                }
            }
        }
    }
    SiftStatus::Ok
}

unsafe extern "C" fn lb_seek_docs(
    c: *mut c_void,
    gid: u32,
    g_out: *mut *const SiftGrp,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: seeks posting cursor and opens doc chunk for `gid`.
    unsafe {
        *g_out = sift_seek((*b).cur, gid);
        r3_seg_sr_unlock(&raw mut (*(*b).seg).sr);
        if (*g_out).is_null() {
            *ok = false;
            return SiftStatus::Ok;
        }
        let mut has = false;
        let st = sift_rs_r3_seg_docs_next((*b).seg, gid, &raw mut (*b).dc, &mut has, eb);
        if st != SiftStatus::Ok {
            return st;
        }
        *ok = has && (*b).dc.sb == gid;
    }
    SiftStatus::Ok
}

unsafe extern "C" fn lb_page_mask_live(
    c: *mut c_void,
    page: c_int,
    m: *mut u64,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    let mut cnt: c_int = 0;
    // SAFETY: intersects `m` with live rows.
    unsafe {
        let st = sift_rs_r3_seg_page_mask_live((*b).seg, &raw const (*b).dc, page, m, &mut cnt, eb);
        if st == SiftStatus::Ok {
            *out = cnt != 0;
        }
        st
    }
}

unsafe extern "C" fn lb_all_tf1(
    c: *mut c_void,
    out: *mut bool,
    _eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: direct Rust call.
    unsafe {
        *out = sift_post_group_all_tf1((*b).pc);
    }
    SiftStatus::Ok
}

unsafe extern "C" fn lb_read_tf(
    c: *mut c_void,
    base: u32,
    cnt: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: grows `blk_tf` if needed and decodes block TFs.
    unsafe {
        let need = cnt + (SIFT_KERN_PAD as u32);
        if need > (*b).tfcap {
            let ncap = need.max(if (*b).tfcap != 0 {
                (*b).tfcap * 2
            } else {
                1024
            });
            let mut nb: *mut c_void = ptr::null_mut();
            let st = if (*b).blk_tf.is_null() {
                r3_host_alloc((*b).cx, ncap as usize, false, false, &mut nb, eb)
            } else {
                r3_host_repalloc((*b).blk_tf.cast(), ncap as usize, false, &mut nb, eb)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            (*b).blk_tf = nb.cast::<u8>();
            (*b).tfcap = ncap;
        }
        sift_post_block_tf((*b).pc, base, cnt, (*b).blk_tf);
    }
    SiftStatus::Ok
}

unsafe extern "C" fn lb_load_dl(
    c: *mut c_void,
    blk: c_int,
    live_pages: u32,
    field: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let b = c.cast::<BoundScan>();
    // SAFETY: loads doc lengths (or field lengths) for `blk`.
    unsafe {
        if field >= 0 {
            sift_rs_r3_seg_block_field_dl(
                (*b).seg,
                &raw const (*b).dc,
                blk,
                live_pages,
                field,
                (*b).dl.as_mut_ptr(),
                eb,
            )
        } else {
            sift_rs_r3_seg_block_dl(
                (*b).seg,
                &raw const (*b).dc,
                blk,
                live_pages,
                (*b).dl.as_mut_ptr(),
                eb,
            )
        }
    }
}

unsafe extern "C" fn lb_row_max_bound(
    c: *mut c_void,
    pg: c_int,
    tm: *const u64,
    tmc: *const u64,
    all_tf1: bool,
    max_q: u8,
    cur_bound: u8,
    rank: *mut u32,
) -> u8 {
    let b = c.cast::<BoundScan>();
    // SAFETY: computes max bound for page `pg`.
    unsafe {
        let drow = if !(*b).dl[pg as usize].is_null() {
            (*b).dl[pg as usize]
        } else {
            (*b).zero.as_ptr()
        };
        let tf = if all_tf1 { ptr::null() } else { (*b).blk_tf };
        sift_bm25_row_max_bound(
            &raw const (*b).bm,
            tm,
            tmc,
            tf,
            drow,
            max_q,
            cur_bound,
            rank,
        )
    }
}

static LB_OPS: SiftLiveBoundsOps = SiftLiveBoundsOps {
    docref_sb: Some(lb_docref_sb),
    read_dirty: Some(lb_read_dirty),
    sb_dirty_blks: Some(lb_sb_dirty),
    release_sr: Some(lb_release_sr),
    check_interrupts: Some(r3_host_check_interrupts),
    peek_gid: Some(lb_peek_gid),
    lookup_disk: Some(lb_lookup_disk),
    seek_docs: Some(lb_seek_docs),
    page_mask_live: Some(lb_page_mask_live),
    group_all_tf1: Some(lb_all_tf1),
    read_block_tf: Some(lb_read_tf),
    load_block_dl: Some(lb_load_dl),
    row_max_bound: Some(lb_row_max_bound),
};

unsafe extern "C" fn bound_term_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    let bs = arg.cast::<BoundScan>();
    // SAFETY: processes one term during live-bounds refresh.
    unsafe {
        if ((*info).flags & SIFT_TERM_INLINE) != 0 || (*info).df == 0 {
            return true;
        }
        let field = if len > 0 && is_field_term(*term.cast::<u8>(), (*bs).nfields) {
            c_int::from(*term.cast::<u8>() - SIFT_FIELD_BASE)
        } else {
            -1
        };
        let mut avgdl = if field >= 0 {
            sift_seg_field_avgdl_ref((*bs).seg, field)
        } else {
            (*(*(*bs).seg).hdr).avgdl_ref
        };
        if avgdl <= 0.0 {
            avgdl = 1.0;
        }
        (*bs).bm = SiftBm25 {
            k1: (*bs).ref_s.k1,
            b: (*bs).ref_s.b,
            avgdl,
            c0: 0.0,
            c1: 0.0,
        };
        (*bs).pc = seg_post_open_local((*bs).seg, info, (*bs).termcx);
        (*bs).gb = sift_post_bounds((*bs).pc, &raw mut (*bs).ngb);
        (*bs).cur = sift_post_cursor((*bs).pc);
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_lb_term(
            (*bs).sess,
            arg,
            &LB_OPS,
            (*info).post_off,
            (*info).df,
            field,
            &mut eb,
        );
        r3_seg_sr_release(&raw mut (*(*bs).seg).sr);
        r3_host_mcxt_reset((*bs).termcx);
        check_r3(st, &eb);
        if let Err(ist) = check_interrupts(&mut eb) {
            check_r3(ist, &eb);
        }
        true
    }
}

/// Refreshes persisted live bound overrides on `seg` (`sift_seg_refresh_bounds`).
///
/// # Safety
/// `seg` must be valid; `ref_p` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_refresh_bounds(
    seg: *mut CSiftSegment,
    ref_p: *const CSiftScoreRef,
) {
    // SAFETY: refreshes live2 bound sidecar on dirty format >= 2 segments.
    unsafe {
        if (*seg).fmt < SIFT_SEGFMT_LIVEROWS {
            return;
        }
        let l = seg_live_of(seg);
        let mut h = CSiftLive2HeaderData::default();
        let mut bh = CSiftLive2BoundsHdr::default();
        let mut has_bh = false;
        let mut eb = SiftErrBuf::zeroed();
        check_r3(r3_seg_live2_header(&l, &mut h, &mut eb), &eb);
        check_r3(
            r3_host_live2_bounds_header(&l, &h, &mut bh, &mut has_bh, &mut eb),
            &eb,
        );
        if !has_bh || bh.ndead == h.ndead {
            return;
        }
        let cx =
            host_mcxt_create_checked(r3_host_mcxt_current(), c"sift live bounds refresh", false);
        let mut termcx: *mut c_void = ptr::null_mut();
        let st_tcx = r3_host_mcxt_create(
            cx,
            c"sift live bounds term".as_ptr(),
            false,
            &mut termcx,
            &mut eb,
        );
        if st_tcx != SiftStatus::Ok {
            r3_host_mcxt_delete(cx);
            check_r3(st_tcx, &eb);
        }
        let mut dm: *mut CDocMap = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(seg, &mut dm, &mut eb), &eb);
        let mut nf: c_int = 0;
        check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        let mut l2: *mut CLive2 = ptr::null_mut();
        check_r3(sift_rs_r3_live2(seg, &mut l2, &mut eb), &eb);
        (*l2).rok = false;
        let ref_s = if !ref_p.is_null() {
            *ref_p
        } else {
            CSiftScoreRef {
                k1: 1.2,
                b: 0.75,
                avgdl: 0.0,
                avgdl_ref: [0.0; SIFT_MAX_FIELDS],
            }
        };
        let mut bs = BoundScan {
            seg,
            live: l,
            h,
            dm,
            ref_s,
            nfields: nf,
            cx,
            termcx,
            sess: ptr::null_mut(),
            pc: ptr::null_mut(),
            cur: ptr::null_mut(),
            gb: ptr::null(),
            ngb: 0,
            dc: MaybeUninit::zeroed().assume_init(),
            bm: SiftBm25::default(),
            blk_tf: ptr::null_mut(),
            tfcap: 0,
            dl: [ptr::null(); SIFT_BLK_PAGES],
            zero: [0u16; SIFT_OFFMASK_WORDS * 64],
        };
        let mut ndirty: u32 = 0;
        let st_col = sift_rs_lb_collect(
            (&raw mut bs).cast(),
            &LB_OPS,
            bh.cap.min(SIFT_LIVE2_BOUNDS_MAX),
            i64::from((*dm).nsb),
            (*(*seg).hdr).sb_lo,
            u64::from(h.nsb).div_ceil(8),
            &mut bs.sess,
            &mut ndirty,
            &mut eb,
        );
        if st_col != SiftStatus::Ok {
            r3_host_mcxt_delete(cx);
            check_r3(st_col, &eb);
        }
        rs_register_drop(cx, bs.sess.cast(), lb_drop_void);
        if ndirty > 0 {
            sift_dict_scan(
                (*seg).dict.cast::<CSiftDict>(),
                ptr::null(),
                0,
                ptr::null(),
                0,
                Some(bound_term_cb),
                (&raw mut bs).cast(),
            );
        }
        let nout = sift_rs_lb_len(bs.sess);
        let mut entries: *mut SiftLive2BoundEntryC = ptr::null_mut();
        if nout > 0 {
            let mut eraw: *mut c_void = ptr::null_mut();
            let st_e = r3_host_alloc(
                cx,
                (nout as usize) * size_of::<SiftLive2BoundEntryC>(),
                false,
                false,
                &mut eraw,
                &mut eb,
            );
            if st_e != SiftStatus::Ok {
                r3_host_mcxt_delete(cx);
                check_r3(st_e, &eb);
            }
            entries = eraw.cast::<SiftLive2BoundEntryC>();
            sift_rs_lb_drain(bs.sess, entries.cast());
        }
        let st_set = r3_host_live2_set_bounds(&l, &h, entries, nout, h.ndead, &mut eb);
        (*l2).bounds_loaded = false;
        (*l2).rok = false;
        r3_seg_sr_release(&raw mut (*seg).sr);
        r3_host_mcxt_delete(cx);
        check_r3(st_set, &eb);
    }
}
