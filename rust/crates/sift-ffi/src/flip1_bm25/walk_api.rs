//! Direct C-ABI entrypoint for `sift_seg_walk` (replaces `src/bm25/bridge/walk.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::tf_ops::CGroupBounds;

use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::query_api::check_r3;
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::bitmap_api::cur_next as sift_next;
use crate::flip1_bm25::chunk::sift_grp_tids;
use crate::flip1_bm25::dict_api::CSiftDict;
use crate::flip1_bm25::dict_read_api::{sift_dict_fst_bytes, sift_dict_scan};
use crate::flip1_bm25::fielddl_api::{
    sift_seg_doc_field_dl, sift_seg_field_avgdl_ref, sift_seg_verify_fields,
};
use crate::flip1_bm25::livebounds_api::CSiftLive2BoundsHdr;
use crate::flip1_bm25::livebounds_walk::{
    SiftDfClassStats, SiftPartStats, sift_rs_df_class, sift_rs_walk_account_df_class,
    sift_rs_walk_account_term, sift_rs_walk_check_dl_row, sift_rs_walk_check_tids,
    sift_rs_walk_term_prefix,
};
use crate::flip1_bm25::pos_api::{
    sift_pos_skip, sift_post_pos_ckpt_ok, sift_post_pos_next, sift_post_pos_reader,
    sift_post_pos_rest,
};
use crate::flip1_bm25::posting_api::{
    sift_post_cursor, sift_post_fmt11_bytes, sift_post_group_stats, sift_post_open,
    sift_post_open_verified, sift_post_window_bound, sift_post_window_seek,
};
use crate::flip1_bm25::posting_tf_api::{sift_post_bounds, sift_post_check, sift_post_group_tf};
use crate::flip1_bm25::walk_verify_api::{verify_dead2, verify_live, verify_live2};
use crate::r3_bm25_ffi::host::{
    check_interrupts, host_alloc_arr_checked, host_mcxt_create_checked, r3_host_mcxt_current,
    r3_host_mcxt_delete, r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_pfree,
};
use crate::r3_bm25_ffi::livestream::{
    sift_rs_r3_doccache_init, sift_rs_r3_sbdocs_get, sift_rs_r3_sbdocs_raw,
};
use crate::r3_bm25_ffi::seg_abi::{
    CDocCache, CDocMap, CSBDocs, CSiftDocChunk, CSiftLive, CSiftLive2HeaderData, CSiftScoreRef,
    CSiftSegment, SIFT_BLK_SHIFT, SIFT_SB_PAGES, SIFT_SEGFMT_F21, SIFT_SEGFMT_LIVEROWS,
    SIFT_SEGFMT_PACKED,
};
use crate::r3_bm25_ffi::segment::{
    sift_rs_r3_docmap, sift_rs_r3_expand_row, sift_rs_r3_index_sb, sift_rs_r3_load_sb,
    sift_rs_r3_seg_docs_next, sift_rs_r3_seg_nfields,
};
use crate::r3_bm25_ffi::walk_post_ffi::{
    sift_rs_walk_finalize_parts, sift_rs_walk_verify_group_bounds, sift_rs_walk_verify_pos_record,
};

const SIFT_DF_CLASSES: usize = 9;
const SIFT_MAX_TERM_BYTES: usize = 255;
const SIFT_DICT_BLOCK: u64 = 32;
const SIFT_TERM_INLINE: u8 = 0x02;
const SIFT_TERM_POS: u8 = 0x08;
const SIFT_FIELD_BASE: u8 = 0x10;
const SIFT_KERN_PAD: usize = 64;
const SIFT_GRP_MAXTIDS: usize = 256 * 512;
const SIFT_SEC_DOCMAP: usize = 0;
const SIFT_SEC_DICT: usize = 2;
const SIFT_SEC_DICTIDX: usize = 3;
const SIFT_STEM_TS: u8 = 2;

/// C-ABI mirror of `SiftSegStats` in `src/bm25/segment/segment.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSegStats {
    pub nterms: u64,
    pub postings: u64,
    pub dict_bytes: u64,
    pub cls: [SiftDfClassStats; SIFT_DF_CLASSES],
    pub parts: SiftPartStats,
}

/// C-ABI mirror of `SiftLiveHeaderData` in `src/core/f1/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftLiveHeaderData {
    pub(super) nsb: u32,
    pub(super) ndead: u32,
}

/// C-ABI callback matching `SiftWalkVisit` in `src/bm25/segment/segment.h`.
pub type SiftWalkVisitFn = Option<
    unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *const SiftTermInfo,
        *const u64,
        *const u8,
        *const u16,
        c_int,
    ),
>;

use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_analyzer_cfg_from_index, r3_host_walk_visit_try, r3_seg_corrupt_msg,
    r3_seg_maint_budget,
};
pub(super) use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_live2_bounds_header, r3_host_live2_dead_all, r3_seg_live_copy, r3_seg_live2_dirty,
    r3_seg_live2_header,
};

#[inline]
pub(super) const fn typealign8(v: u64) -> u64 {
    (v + 7) & !7
}

#[inline]
fn dl_row_bytes(code: c_int, n: u16) -> u64 {
    let bits = 16u64 >> (code as u32);
    (u64::from(n) * bits).div_ceil(8)
}

pub(super) unsafe fn walk_corrupt_fmt(seg: *mut CSiftSegment, args: core::fmt::Arguments<'_>) -> ! {
    struct Buf {
        b: [u8; 384],
        n: usize,
    }
    impl core::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let take = s.len().min(self.b.len() - 1 - self.n);
            self.b[self.n..self.n + take].copy_from_slice(&s.as_bytes()[..take]);
            self.n += take;
            Ok(())
        }
    }
    let mut out = Buf {
        b: [0u8; 384],
        n: 0,
    };
    let _ = core::fmt::Write::write_fmt(&mut out, args);
    out.b[out.n] = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reports segment corruption error with zero live `Drop` locals.
    let st = unsafe {
        r3_seg_corrupt_msg(
            (*seg).index,
            (*seg).entry.seg_gen,
            out.b.as_ptr().cast(),
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    unreachable!()
}

pub(super) unsafe fn walk_corrupt(seg: *mut CSiftSegment, msg: &str) -> ! {
    // SAFETY: delegates to `walk_corrupt_fmt`.
    unsafe { walk_corrupt_fmt(seg, format_args!("{msg}")) }
}

pub(super) unsafe fn dl_row_of(dm: *mut CDocMap, page: c_int, eb: *mut SiftErrBuf) -> *const u16 {
    // SAFETY: expands row if compressed (dlcode != 0) or returns row pointer directly.
    unsafe {
        let p = page as usize;
        if (*dm).dlcode == 0 {
            return (*(*dm).ix).rows[p].cast::<u16>();
        }
        if (((*dm).xdone[p >> 6] >> (p & 63)) & 1) == 0 {
            let st = sift_rs_r3_expand_row(dm, page, eb);
            check_r3(st, &*eb);
        }
        (*dm).xdl.add((*(*dm).ix).xoff[p] as usize)
    }
}

pub(super) struct Walk {
    pub(super) seg: *mut CSiftSegment,
    pub(super) ref_s: CSiftScoreRef,
    pub(super) verify: bool,
    pub(super) stops: bool,
    pub(super) st: *mut CSiftSegStats,
    pub(super) visit: SiftWalkVisitFn,
    pub(super) arg: *mut c_void,
    pub(super) ndocs: u64,
    pub(super) dc: CDocCache,
    pub(super) tcxt: *mut c_void,
    pub(super) tids: *mut u64,
    pub(super) gtf: *mut u8,
    pub(super) gdl: *mut u16,
    pub(super) prev: [u8; SIFT_MAX_TERM_BYTES],
    pub(super) prevlen: c_int,
    pub(super) nslots: u32,
}

unsafe fn walk_docs(w: *mut Walk) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: walks every SB in `docmap(seg)` and verifies doc counts & dl totals.
    unsafe {
        let seg = (*w).seg;
        let mut dm: *mut CDocMap = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(seg, &mut dm, &mut eb), &eb);
        let mut sum: u64 = 0;
        for i in 0..i64::from((*dm).nsb) {
            check_r3(sift_rs_r3_load_sb(seg, dm, i, &mut eb), &eb);
            check_r3(sift_rs_r3_index_sb(seg, dm, &mut eb), &eb);
            (*(*w).st).parts.docmap_presence += (*dm).reclen;
            for p in 0..SIFT_SB_PAGES {
                let ix = &*(*dm).ix;
                let om = (*dm)
                    .om
                    .add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS);
                let blk = (*dm).current.sb * (SIFT_SB_PAGES as u32) + (p as u32);
                let row = if !ix.rows[p].is_null() {
                    dl_row_of(dm, p as c_int, &mut eb)
                } else {
                    ptr::null()
                };
                if !row.is_null() {
                    let mut bad_off: c_int = 0;
                    let mut bad_dl: u16 = 0;
                    let rb = dl_row_bytes((*dm).dlcode, ix.rowlen[p]);
                    (*(*w).st).parts.docmap_dl += rb;
                    (*(*w).st).parts.docmap_presence -= rb;
                    if !sift_rs_walk_check_dl_row(
                        om,
                        row,
                        c_int::from(ix.rowlen[p]),
                        (*w).verify,
                        &raw mut (*w).ndocs,
                        &mut sum,
                        &mut bad_off,
                        &mut bad_dl,
                    ) {
                        walk_corrupt_fmt(
                            seg,
                            format_args!("Absent slot ({blk},{}) has dl {bad_dl}.", bad_off + 1),
                        );
                    }
                }
            }
            if let Err(ist) = check_interrupts(&mut eb) {
                check_r3(ist, &eb);
            }
        }
        let h = &*(*seg).hdr;
        if (*w).ndocs != h.ndocs || sum != h.sum_dl {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "DOCMAP holds {} docs and {} tokens, the header {} and {}.",
                    (*w).ndocs,
                    sum,
                    h.ndocs,
                    h.sum_dl
                ),
            );
        }
    }
}

unsafe fn check_record(
    w: *mut Walk,
    pr: *mut crate::flip1_bm25::pos_api::CSiftPosReader,
    term: *const c_char,
    len: c_int,
    rank: u32,
    key: u64,
    tf: u8,
    dl: u16,
) {
    // SAFETY: verifies one position record for `(term, rank, key, tf, dl)`.
    unsafe {
        let mut reclen: u32 = 0;
        let mut cnt: u32 = 0;
        let mut last: u32 = 0;
        let ckpt = sift_post_pos_ckpt_ok(pr, rank);
        let rec = sift_post_pos_next(pr, &mut reclen);
        let end = rec.add(reclen as usize);
        let tbytes = core::slice::from_raw_parts(term.cast::<u8>(), len.max(0) as usize);
        let tstr = core::str::from_utf8(tbytes).unwrap_or("");
        if sift_pos_skip(rec, end, &mut cnt, &mut last) != end {
            walk_corrupt_fmt(
                (*w).seg,
                format_args!(
                    "Posting ({},{}) of \"{tstr}\" has a position record of {reclen} bytes holding another number.",
                    (key >> 16) as u32,
                    (key & 0xFFFF) as u32
                ),
            );
        }
        if !sift_rs_walk_verify_pos_record(ckpt, tf, dl, cnt, last, (*w).stops) {
            walk_corrupt_fmt(
                (*w).seg,
                format_args!(
                    "Posting ({},{}) of \"{tstr}\" has {cnt} positions ending at {last} for tf {tf}, dl {dl}.",
                    (key >> 16) as u32,
                    (key & 0xFFFF) as u32
                ),
            );
        }
    }
}

unsafe extern "C" fn walk_term_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    let w = arg.cast::<Walk>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: walks and optionally verifies one dictionary term and all its postings.
    unsafe {
        let seg = (*w).seg;
        let old = r3_host_mcxt_switch((*w).tcxt);
        let mut shared: c_int = 0;
        let tbytes = core::slice::from_raw_parts(term.cast::<u8>(), len.max(0) as usize);
        let tstr = core::str::from_utf8(tbytes).unwrap_or("");
        if !sift_rs_walk_term_prefix(
            (*w).prev.as_ptr(),
            (*w).prevlen,
            term.cast::<u8>(),
            len,
            (*w).verify,
            (*(*w).st).nterms % SIFT_DICT_BLOCK == 0,
            &mut shared,
        ) {
            let pbytes =
                core::slice::from_raw_parts((*w).prev.as_ptr(), (*w).prevlen.max(0) as usize);
            let pstr = core::str::from_utf8(pbytes).unwrap_or("");
            walk_corrupt_fmt(
                seg,
                format_args!("Dictionary term \"{tstr}\" follows \"{pstr}\"."),
            );
        }
        ptr::copy_nonoverlapping(term.cast::<u8>(), (*w).prev.as_mut_ptr(), len as usize);
        (*w).prevlen = len;
        if u64::from((*info).df) > (*w).ndocs {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "Term \"{tstr}\" has df {} in a segment of {} docs.",
                    (*info).df,
                    (*w).ndocs
                ),
            );
        }
        if (*w).verify && (*seg).fmt >= SIFT_SEGFMT_LIVEROWS {
            let expected = if ((*info).flags & SIFT_TERM_INLINE) != 0 {
                -1
            } else {
                let s = (*w).nslots as i32;
                (*w).nslots += 1;
                s
            };
            if (*info).slot != expected {
                walk_corrupt_fmt(
                    seg,
                    format_args!(
                        "Term \"{tstr}\" has slot {}, expected {expected}.",
                        (*info).slot
                    ),
                );
            }
        }
        let c = if (*w).verify {
            sift_post_open_verified(&raw mut (*seg).sr, info, (*w).tcxt)
        } else {
            sift_post_open(&raw mut (*seg).sr, info, (*w).tcxt)
        };
        if (*w).verify {
            sift_post_check(c);
        }
        let pr = if (*w).verify && ((*info).flags & SIFT_TERM_POS) != 0 {
            sift_post_pos_reader(c.cast(), (*w).tcxt)
        } else {
            ptr::null_mut()
        };
        let mut nb: c_int = 0;
        let b = sift_post_bounds(c, &mut nb);
        let mut ng: u32 = 0;
        let mut nrows: u32 = 0;
        sift_post_group_stats(c, &mut ng, &mut nrows);
        sift_rs_walk_account_term(
            &raw mut (*(*w).st).parts,
            (*seg).fmt >= SIFT_SEGFMT_PACKED,
            (*seg).fmt >= SIFT_SEGFMT_F21,
            shared,
            len,
            info,
            ng,
            nrows,
            sift_post_fmt11_bytes(c),
        );
        let mut bi: c_int = 0;
        let mut n: u32 = 0;
        let mut prev: u64 = 0;
        let cur = sift_post_cursor(c);
        let mut nf: c_int = 0;
        if (*w).verify {
            check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        }
        loop {
            let g = sift_next(cur);
            if g.is_null() {
                break;
            }
            let k = sift_grp_tids(g, ptr::null(), (*w).tids);
            if k == 0 || n + k > (*info).df || ((*g).n != 0 && (*g).n != k) || (*g).base != n {
                walk_corrupt_fmt(
                    seg,
                    format_args!("Term \"{tstr}\" decodes past its df {}.", (*info).df),
                );
            }
            sift_post_group_tf(c, (*w).gtf);
            if !b.is_null() {
                while bi < nb && (*b.add(bi as usize)).gid < (*g).gid {
                    bi += 1;
                }
            } else {
                bi = sift_post_window_seek(c, bi as u32, (*g).gid) as c_int;
            }
            let bound: *const CGroupBounds = if bi == nb {
                ptr::null()
            } else if !b.is_null() {
                b.add(bi as usize)
            } else {
                sift_post_window_bound(c, bi as u32)
            };
            if bound.is_null() || (*bound).gid != (*g).gid {
                walk_corrupt_fmt(
                    seg,
                    format_args!("Term \"{tstr}\" has no bound for SB {}.", (*g).gid),
                );
            }
            let mut docs: *mut CSBDocs = ptr::null_mut();
            check_r3(
                sift_rs_r3_sbdocs_get(&raw mut (*w).dc, (*g).gid, &mut docs, &mut eb),
                &eb,
            );
            let mut bad_idx: u32 = 0;
            let bad_rc = sift_rs_walk_check_tids((*w).tids, k, (*g).gid, n, prev, &mut bad_idx);
            if bad_rc == 1 {
                let bt = *(*w).tids.add(bad_idx as usize);
                walk_corrupt_fmt(
                    seg,
                    format_args!(
                        "Posting ({},{}) of \"{tstr}\" lies in a group of SB {}.",
                        (bt >> 16) as u32,
                        (bt & 0xFFFF) as u32,
                        (*g).gid
                    ),
                );
            }
            if bad_rc == 2 {
                walk_corrupt_fmt(
                    seg,
                    format_args!("Postings of \"{tstr}\" are out of order."),
                );
            }
            let first_b = *term.cast::<u8>();
            let field_term = (*w).verify
                && nf > 0
                && first_b >= SIFT_FIELD_BASE
                && first_b < SIFT_FIELD_BASE + (nf as u8);
            let bdl = if field_term {
                host_alloc_arr_checked::<u16>(r3_host_mcxt_current(), k as usize, false, false)
            } else {
                (*w).gdl
            };
            let avgdl = if field_term {
                sift_seg_field_avgdl_ref(seg, c_int::from(first_b - SIFT_FIELD_BASE))
            } else {
                (*w).ref_s.avgdl
            };
            for j in 0..(k as usize) {
                let mut slot: u32 = 0;
                let mut dl_v: u16 = 0;
                let tid = *(*w).tids.add(j);
                check_r3(
                    sift_rs_r3_sbdocs_raw(
                        &raw mut (*w).dc,
                        docs,
                        tid,
                        &mut slot,
                        &mut dl_v,
                        &mut eb,
                    ),
                    &eb,
                );
                *(*w).gdl.add(j) = dl_v;
                if field_term {
                    let mut dc = MaybeUninit::<CSiftDocChunk>::zeroed().assume_init();
                    let mut has = false;
                    check_r3(
                        sift_rs_r3_seg_docs_next(seg, (*g).gid, &mut dc, &mut has, &mut eb),
                        &eb,
                    );
                    let f = c_int::from(first_b - SIFT_FIELD_BASE);
                    let page = (((tid >> 16) as usize) & (SIFT_SB_PAGES - 1)) as c_int;
                    *bdl.add(j) = sift_seg_doc_field_dl(
                        seg,
                        &dc,
                        page,
                        ((tid & 0xFFFF) as c_int) - 1,
                        ptr::null(),
                        0,
                        f,
                    );
                }
                if !pr.is_null() {
                    check_record(
                        w,
                        pr,
                        term,
                        len,
                        n + (j as u32),
                        tid,
                        *(*w).gtf.add(j),
                        *(*w).gdl.add(j),
                    );
                }
            }
            if (*w).verify {
                let mut b_idx: u32 = 0;
                let mut b_ub: u8 = 0;
                if !sift_rs_walk_verify_group_bounds(
                    (*w).ref_s.k1,
                    (*w).ref_s.b,
                    avgdl,
                    (*w).tids,
                    (*w).gtf,
                    bdl,
                    k,
                    (*info).max_bound,
                    (*bound).bound,
                    (*bound).blk_bound.as_ptr(),
                    &mut b_idx,
                    &mut b_ub,
                ) {
                    let bt = *(*w).tids.add(b_idx as usize);
                    let bslot = (((bt >> 16) as usize) & (SIFT_SB_PAGES - 1)) >> SIFT_BLK_SHIFT;
                    walk_corrupt_fmt(
                        seg,
                        format_args!(
                            "Posting ({},{}) of \"{tstr}\" (tf {}, dl {}, bound {b_ub}) exceeds its bounds {}/{}/{}.",
                            (bt >> 16) as u32,
                            (bt & 0xFFFF) as u32,
                            *(*w).gtf.add(b_idx as usize),
                            *(*w).gdl.add(b_idx as usize),
                            (*info).max_bound,
                            (*bound).bound,
                            (*bound).blk_bound[bslot]
                        ),
                    );
                }
            }
            if field_term {
                r3_host_pfree(bdl.cast());
            }
            prev = *(*w).tids.add((k - 1) as usize);
            if (*w).visit.is_some() {
                check_r3(
                    r3_host_walk_visit_try(
                        (*w).visit,
                        (*w).arg,
                        term,
                        len,
                        info,
                        (*w).tids,
                        (*w).gtf,
                        (*w).gdl,
                        k as c_int,
                        &mut eb,
                    ),
                    &eb,
                );
            }
            n += k;
        }
        if n != (*info).df {
            walk_corrupt_fmt(
                seg,
                format_args!("Term \"{tstr}\" has {n} postings, df {}.", (*info).df),
            );
        }
        if !pr.is_null() {
            let rest = sift_post_pos_rest(pr);
            if rest != 0 {
                walk_corrupt_fmt(
                    seg,
                    format_args!(
                        "Term \"{tstr}\" has {rest} bytes of positions after its {} postings.",
                        (*info).df
                    ),
                );
            }
        }
        let cls_i = sift_rs_df_class((*info).df.max(1)) as usize;
        sift_rs_walk_account_df_class(&raw mut (*(*w).st).cls[cls_i], n, info);
        (*(*w).st).nterms += 1;
        (*(*w).st).postings += u64::from(n);
        r3_host_mcxt_switch(old);
        r3_host_mcxt_reset((*w).tcxt);
        true
    }
}

/// Walks and optionally verifies an entire BM25 segment (`sift_seg_walk`).
///
/// # Safety
/// `seg`, `ref_p`, and `st` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_walk(
    seg: *mut CSiftSegment,
    ref_p: *const CSiftScoreRef,
    verify: bool,
    st_out: *mut CSiftSegStats,
    visit: SiftWalkVisitFn,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: walks docmap, liveness, dictionary, postings, and optional field lengths.
    unsafe {
        ptr::write_bytes(st_out, 0, 1);
        let mut ref_s = *ref_p;
        ref_s.avgdl = (*(*seg).hdr).avgdl_ref;
        let mut stops = false;
        if !(*seg).index.is_null() {
            let mut cfg = MaybeUninit::<SiftAnalyzerConfig>::zeroed().assume_init();
            check_r3(
                r3_host_analyzer_cfg_from_index((*seg).index, &mut cfg, &mut eb),
                &eb,
            );
            stops = cfg.stemmer == SIFT_STEM_TS || cfg.nfields > 0;
        }
        let cur = r3_host_mcxt_current();
        let tcxt = host_mcxt_create_checked(cur, c"sift walk term", false);
        let mut w = Walk {
            seg,
            ref_s,
            verify,
            stops,
            st: st_out,
            visit,
            arg,
            ndocs: 0,
            dc: MaybeUninit::zeroed().assume_init(),
            tcxt,
            tids: host_alloc_arr_checked::<u64>(cur, SIFT_GRP_MAXTIDS, false, false),
            gtf: host_alloc_arr_checked::<u8>(cur, SIFT_GRP_MAXTIDS + SIFT_KERN_PAD, false, false),
            gdl: host_alloc_arr_checked::<u16>(cur, SIFT_GRP_MAXTIDS, false, false),
            prev: [0u8; SIFT_MAX_TERM_BYTES],
            prevlen: -1,
            nslots: 0,
        };
        check_r3(
            sift_rs_r3_doccache_init(
                &raw mut w.dc,
                seg,
                r3_host_mcxt_current(),
                r3_seg_maint_budget() / 2,
                ptr::null_mut(),
                &mut eb,
            ),
            &eb,
        );
        let s = &(*(*seg).hdr).sections;
        let dict = (*seg).dict.cast::<CSiftDict>();
        let fst_bytes = sift_dict_fst_bytes(dict);
        (*st_out).dict_bytes = s[SIFT_SEC_DICT].len
            + s[SIFT_SEC_DICTIDX].len
            + u64::from((*(*seg).hdr).dictroot_n) * (size_of::<u64>() as u64)
            + fst_bytes;
        walk_docs(&mut w);
        if verify && (*seg).fmt >= SIFT_SEGFMT_LIVEROWS {
            verify_live2(&mut w);
        } else if verify {
            verify_live(&mut w);
        }
        sift_dict_scan(
            dict,
            ptr::null(),
            0,
            ptr::null(),
            0,
            Some(walk_term_cb),
            (&raw mut w).cast(),
        );
        if verify {
            let mut nf: c_int = 0;
            check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
            if nf > 0 {
                sift_seg_verify_fields(seg);
            }
        }
        if (*st_out).nterms != (*(*seg).hdr).nterms {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "Dictionary holds {} terms, the header {}.",
                    (*st_out).nterms,
                    (*(*seg).hdr).nterms
                ),
            );
        }
        let mut dm: *mut CDocMap = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(seg, &mut dm, &mut eb), &eb);
        sift_rs_walk_finalize_parts(
            &raw mut (*st_out).parts,
            s[SIFT_SEC_DOCMAP].off,
            s[SIFT_SEC_DOCMAP].len,
            (*dm).dir_off,
            (*dm).recs_end,
            s[SIFT_SEC_DICT].len,
            s[SIFT_SEC_DICTIDX].len,
            u64::from((*(*seg).hdr).dictroot_n),
            sift_dict_fst_bytes(dict),
        );
        if verify && (*seg).fmt >= SIFT_SEGFMT_LIVEROWS {
            verify_dead2(&mut w);
        }
        r3_host_mcxt_delete(tcxt);
    }
}
