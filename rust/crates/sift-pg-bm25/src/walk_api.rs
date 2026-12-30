use crate::bitmap_api::cur_next as sift_next;
use crate::chunk::sift_grp_tids;
use crate::dict_api::CSiftDict;
use crate::dict_read_api::{sift_dict_fst_bytes, sift_dict_scan};
use crate::fielddl_api::{sift_seg_doc_field_dl, sift_seg_field_avgdl_ref, sift_seg_verify_fields};
use crate::host::{
    check_interrupts, host_alloc_arr_checked, host_mcxt_create_checked, pg_mcxt_current,
    pg_mcxt_delete, pg_mcxt_reset, pg_pfree,
};
use crate::livebounds_walk::{
    SiftDfClassStats, SiftPartStats, SiftRsWalkAccountTermArgs, sift_rs_df_class,
    sift_rs_walk_account_df_class, sift_rs_walk_account_term, sift_rs_walk_check_dl_row,
    sift_rs_walk_check_tids, sift_rs_walk_term_prefix,
};
use crate::livestream::{sift_rs_r3_doccache_init, sift_rs_r3_sbdocs_get, sift_rs_r3_sbdocs_raw};
use crate::pos_api::{
    sift_pos_skip, sift_post_pos_ckpt_ok, sift_post_pos_next, sift_post_pos_reader,
    sift_post_pos_rest,
};
use crate::posting_api::{
    sift_post_cursor, sift_post_fmt11_bytes, sift_post_group_stats, sift_post_open,
    sift_post_open_verified, sift_post_window_bound, sift_post_window_seek,
};
use crate::posting_tf_api::{sift_post_bounds, sift_post_check, sift_post_group_tf};
use crate::query_api::check_r3;
use crate::seg_abi::{
    CDocCache, CDocMap, CSiftDocChunk, CSiftScoreRef, CSiftSegment, SIFT_BLK_SHIFT, SIFT_SB_PAGES,
    SIFT_SEGFMT_F21, SIFT_SEGFMT_LIVEROWS, SIFT_SEGFMT_PACKED,
};
use crate::segment::{
    docmap_rs, expand_row_rs, index_sb_rs, load_sb_rs, seg_docs_next_rs, seg_nfields_rs,
};
use crate::walk_post::{sift_rs_walk_finalize_parts, sift_rs_walk_verify_group_bounds};
use crate::walk_verify_api::{verify_dead2, verify_live, verify_live2};
use crate::{SiftAnalyzerConfig, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::posting::tf::CGroupBounds;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
const SIFT_DICT_BLOCK: u64 = 32;
use crate::consts::{
    SIFT_DF_CLASSES, SIFT_FIELD_BASE, SIFT_GRP_MAXTIDS, SIFT_KERN_PAD, SIFT_MAX_TERM_BYTES,
    SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_STEM_TS, SIFT_TERM_INLINE, SIFT_TERM_POS,
};
use crate::seg_abi::SIFT_SEC_DOCMAP;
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
sift_pg_base::from_zeros!(CSiftSegStats);
/// C-ABI mirror of `SiftLiveHeaderData` in `src/core/f1/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftLiveHeaderData {
    pub(super) nsb: u32,
    pub(super) ndead: u32,
}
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
use crate::dispatch::io::{
    pg_analyzer_cfg_from_index, pg_walk_visit_try, seg_corrupt_msg, seg_maint_budget,
};
pub(super) use crate::dispatch::io::{
    pg_live2_bounds_header, pg_live2_dead_all, seg_live_copy, seg_live2_dirty, seg_live2_header,
};
#[inline]
pub(super) const fn typealign8(v: u64) -> u64 {
    (v + 7) & !7
}
pub(super) unsafe fn walk_corrupt_fmt(seg: *mut CSiftSegment, args: core::fmt::Arguments<'_>) -> ! {
    struct WalkBuf {
        b: [u8; 384],
        n: usize,
    }
    impl core::fmt::Write for WalkBuf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let take = s.len().min(self.b.len() - 1 - self.n);
            self.b[self.n..self.n + take].copy_from_slice(&s.as_bytes()[..take]);
            self.n += take;
            Ok(())
        }
    }
    let mut out = WalkBuf {
        b: [0u8; 384],
        n: 0,
    };
    let _ = core::fmt::Write::write_fmt(&mut out, args);
    out.b[out.n] = 0;
    unsafe {
        crate::host::unwrap_or_raise(seg_corrupt_msg(
            (*seg).index,
            (*seg).entry.seg_gen,
            out.b.as_ptr().cast(),
        ));
    }
    sift_pg_base::guard::diverge_abort("walk_corrupt_fmt")
}
pub(super) unsafe fn walk_corrupt(seg: *mut CSiftSegment, msg: &str) -> ! {
    unsafe { walk_corrupt_fmt(seg, format_args!("{msg}")) }
}
pub(super) unsafe fn dl_row_of(dm: *mut CDocMap, page: c_int, eb: &mut SiftErrBuf) -> *const u16 {
    unsafe {
        let p = page as usize;
        if (*dm).dlcode == 0 {
            return (*(*dm).ix).rows[p].cast::<u16>();
        }
        if (((*dm).xdone[p >> 6] >> (p & 63)) & 1) == 0 {
            if let Err(st) = expand_row_rs(&mut *dm, p, eb) {
                check_r3(st, &*eb);
            }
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
    pub(super) tcxt: *mut sift_abi::HostMemCtx,
    pub(super) tids: *mut u64,
    pub(super) gtf: *mut u8,
    pub(super) gdl: *mut u16,
    pub(super) prev: [u8; SIFT_MAX_TERM_BYTES],
    pub(super) prevlen: c_int,
    pub(super) nslots: u32,
}
fn walk_docs(w: &mut Walk) {
    let mut eb = SiftErrBuf::default();
    unsafe {
        let seg = w.seg;
        let dm = crate::query_api::checked_res(|eb| docmap_rs(&mut *seg, eb));
        let mut sum = 0u64;
        for i in 0..i64::from((*dm).nsb) {
            crate::query_api::checked_res(|eb| {
                load_sb_rs(&mut *seg, &mut *dm, i, eb)?;
                index_sb_rs(&mut *seg, &mut *dm, eb)
            });
            (*w.st).parts.docmap_presence += (*dm).reclen;
            for p in 0..SIFT_SB_PAGES {
                let ix = &*(*dm).ix;
                let om = (*dm)
                    .om
                    .add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS);
                let blk = (*dm).current.sb * (SIFT_SB_PAGES as u32) + (p as u32);
                let row = if !ix.rows[p].is_null() {
                    dl_row_of(dm, p as i32, &mut eb)
                } else {
                    ptr::null()
                };
                if !row.is_null() {
                    let mut bad_off: c_int = 0;
                    let mut bad_dl = 0u16;
                    let rb = sift_bm25::segment::dl_row_bytes((*dm).dlcode, ix.rowlen[p] as usize)
                        as u64;
                    (*w.st).parts.docmap_dl += rb;
                    (*w.st).parts.docmap_presence -= rb;
                    if !sift_rs_walk_check_dl_row(
                        om,
                        opt_slice(row, c_int::from(ix.rowlen[p]).max(0) as usize),
                        w.verify,
                        &raw mut w.ndocs,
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
        if w.ndocs != h.ndocs || sum != h.sum_dl {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "DOCMAP holds {} docs and {} tokens, the header {} and {}.",
                    w.ndocs, sum, h.ndocs, h.sum_dl
                ),
            );
        }
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn check_record(
    w: &mut Walk,
    pr: *mut crate::pos_api::CSiftPosReader,
    term: *const c_char,
    len: c_int,
    rank: u32,
    key: u64,
    tf: u8,
    dl: u16,
) {
    unsafe {
        let (mut reclen, mut cnt, mut last) = (0u32, 0u32, 0u32);
        let ckpt = sift_post_pos_ckpt_ok(pr, rank);
        let rec = sift_post_pos_next(pr, &mut reclen);
        let end = rec.add(reclen as usize);
        let tbytes = opt_slice(term.cast::<u8>(), len.max(0) as usize);
        let tstr = core::str::from_utf8(tbytes).unwrap_or("");
        if sift_pos_skip(rec, end, &mut cnt, &mut last) != end {
            walk_corrupt_fmt(
                w.seg,
                format_args!(
                    "Posting ({},{}) of \"{tstr}\" has a position record of {reclen} bytes holding another number.",
                    (key >> 16) as u32,
                    (key & 0xFFFF) as u32
                ),
            );
        }
        if !sift_bm25::walk_verify::verify_pos_record_meta(ckpt, tf, dl, cnt, last, w.stops) {
            walk_corrupt_fmt(
                w.seg,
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
    sift_pg_base::ffi_catch_or!(false, {
        let w = arg.cast::<Walk>();
        let mut eb = SiftErrBuf::default();
        unsafe {
            let seg = (*w).seg;
            let _old_mcxt = crate::dispatch::PgMcxtGuard::switch((*w).tcxt);
            let mut shared: c_int = 0;
            let tbytes = opt_slice(term.cast::<u8>(), len.max(0) as usize);
            let tstr = core::str::from_utf8(tbytes).unwrap_or("");
            if !sift_rs_walk_term_prefix(
                (*w).prev.as_ptr(),
                (*w).prevlen,
                opt_slice(term.cast::<u8>(), len.max(0) as usize),
                (*w).verify,
                (*(*w).st).nterms % SIFT_DICT_BLOCK == 0,
                &mut shared,
            ) {
                let pbytes = opt_slice((*w).prev.as_ptr(), (*w).prevlen.max(0) as usize);
                let pstr = core::str::from_utf8(pbytes).unwrap_or("");
                walk_corrupt_fmt(
                    seg,
                    format_args!("Dictionary term \"{tstr}\" follows \"{pstr}\"."),
                );
            }
            sift_pg_base::guard::copy_opt(
                term.cast::<u8>(),
                (*w).prev.as_mut_ptr(),
                len.max(0) as usize,
            );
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
            let (mut ng, mut nrows) = (0u32, 0u32);
            sift_post_group_stats(&*c, &mut ng, &mut nrows);
            sift_rs_walk_account_term(SiftRsWalkAccountTermArgs {
                ps: &mut (*(*w).st).parts,
                packed: (*seg).fmt >= SIFT_SEGFMT_PACKED,
                fmt64: (*seg).fmt >= SIFT_SEGFMT_F21,
                shared,
                len,
                info: &*info,
                ng,
                nrows,
                fmt11_bytes: sift_post_fmt11_bytes(&*c),
            });
            let mut bi: c_int = 0;
            let (mut n, mut prev) = (0u32, 0u64);
            let cur = sift_post_cursor(c);
            let nf = if (*w).verify {
                crate::query_api::checked_res(|eb| seg_nfields_rs(&mut *seg, eb))
            } else {
                0
            };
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
                    let bs = sift_pg_base::guard::opt_slice(b, nb.max(0) as usize);
                    bi += bs[bi as usize..]
                        .iter()
                        .take_while(|x| x.gid < (*g).gid)
                        .count() as i32;
                } else {
                    bi = sift_post_window_seek(c, bi as u32, (*g).gid) as i32;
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
                let mut docs = ptr::null_mut();
                check_r3(
                    sift_rs_r3_sbdocs_get(&mut (*w).dc, (*g).gid, &mut docs, &mut eb),
                    &eb,
                );
                let mut bad_idx = 0u32;
                let bad_rc = sift_rs_walk_check_tids(
                    opt_slice((*w).tids, k as usize),
                    (*g).gid,
                    n,
                    prev,
                    &mut bad_idx,
                );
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
                    host_alloc_arr_checked::<u16>(pg_mcxt_current(), k as usize, false, false)
                } else {
                    (*w).gdl
                };
                let avgdl = if field_term {
                    sift_seg_field_avgdl_ref(seg, c_int::from(first_b - SIFT_FIELD_BASE))
                } else {
                    (*w).ref_s.avgdl
                };
                for j in 0..(k as usize) {
                    let (mut slot, mut dl_v) = (0u32, 0u16);
                    let tid = *(*w).tids.add(j);
                    check_r3(
                        sift_rs_r3_sbdocs_raw(
                            &mut (*w).dc,
                            &*docs,
                            tid,
                            &mut slot,
                            &mut dl_v,
                            &mut eb,
                        ),
                        &eb,
                    );
                    *(*w).gdl.add(j) = dl_v;
                    if field_term {
                        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
                        let _ = crate::query_api::checked_res(|eb| {
                            seg_docs_next_rs(&mut *seg, (*g).gid, &mut dc, eb)
                        });
                        let f = c_int::from(first_b - SIFT_FIELD_BASE);
                        let page = (((tid >> 16) as usize) & (SIFT_SB_PAGES - 1)) as i32;
                        *bdl.add(j) = sift_seg_doc_field_dl(
                            seg,
                            &dc,
                            page,
                            ((tid & 0xFFFF) as i32) - 1,
                            ptr::null(),
                            0,
                            f,
                        );
                    }
                    if !pr.is_null() {
                        check_record(
                            &mut *(w),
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
                    let (mut b_idx, mut b_ub) = (0u32, 0u8);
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
                    pg_pfree(bdl);
                }
                prev = *(*w).tids.add((k - 1) as usize);
                if (*w).visit.is_some() {
                    crate::host::unwrap_or_raise(pg_walk_visit_try(
                        (*w).visit,
                        (*w).arg,
                        term,
                        len,
                        info,
                        (*w).tids,
                        (*w).gtf,
                        (*w).gdl,
                        k as i32,
                    ));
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
            sift_rs_walk_account_df_class(&mut (*(*w).st).cls[cls_i], n, &*info);
            (*(*w).st).nterms += 1;
            (*(*w).st).postings += u64::from(n);
            drop(_old_mcxt);
            pg_mcxt_reset((*w).tcxt);
            true
        }
    })
}
pub unsafe extern "C" fn sift_seg_walk(
    seg: *mut CSiftSegment,
    ref_p: *const CSiftScoreRef,
    verify: bool,
    st_out: *mut CSiftSegStats,
    visit: SiftWalkVisitFn,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::default();
    unsafe {
        *st_out = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ref_s = *ref_p;
        ref_s.avgdl = (*(*seg).hdr).avgdl_ref;
        let mut stops = false;
        if !(*seg).index.is_null() {
            let mut cfg = <SiftAnalyzerConfig as FromZeros>::new_zeroed();
            crate::host::unwrap_or_raise(pg_analyzer_cfg_from_index((*seg).index, &mut cfg));
            stops = cfg.stemmer == SIFT_STEM_TS || cfg.nfields > 0;
        }
        let cur = pg_mcxt_current();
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
            dc: FromZeros::new_zeroed(),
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
                &mut w.dc,
                seg,
                pg_mcxt_current(),
                seg_maint_budget() / 2,
                ptr::null_mut(),
                &mut eb,
            ),
            &eb,
        );
        let s = &(*(*seg).hdr).sections;
        let dict = (*seg).dict.cast::<CSiftDict>();
        let fst_bytes = sift_dict_fst_bytes(&*dict);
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
        if verify && crate::query_api::checked_res(|eb| seg_nfields_rs(&mut *seg, eb)) > 0 {
            sift_seg_verify_fields(seg);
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
        let dm = crate::query_api::checked_res(|eb| docmap_rs(&mut *seg, eb));
        sift_rs_walk_finalize_parts(
            &raw mut (*st_out).parts,
            s[SIFT_SEC_DOCMAP].off,
            s[SIFT_SEC_DOCMAP].len,
            (*dm).dir_off,
            (*dm).recs_end,
            s[SIFT_SEC_DICT].len,
            s[SIFT_SEC_DICTIDX].len,
            u64::from((*(*seg).hdr).dictroot_n),
            sift_dict_fst_bytes(&*dict),
        );
        if verify && (*seg).fmt >= SIFT_SEGFMT_LIVEROWS {
            verify_dead2(&mut w);
        }
        pg_mcxt_delete(tcxt);
    }
}
