use crate::bitmap_api::{cur_seek as sift_seek, sift_cur_peek_gid};
use crate::bmw128::{SiftLive2BoundEntryC, sift_rs_live2_apply_bounds};
use crate::consts::{
    SIFT_FIELD_BASE, SIFT_KERN_PAD, SIFT_LIVE2_BOUNDS_MAX, SIFT_TERM_INLINE,
};
use crate::deadkeys::sift_bm25_row_max_bound;
use crate::dict_api::CSiftDict;
use crate::dict_read_api::sift_dict_scan;
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::{
    check_interrupts, check_interrupts_err, host_mcxt_create_checked, pg_alloc, pg_mcxt_create,
    pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset, pg_repalloc, rs_register_drop,
    status_to_err as lb_err,
};
use crate::livebounds_walk::sift_rs_sb_dirty_blocks;
use crate::liveness::{sift_rs_r3_live2, sift_rs_r3_live2_rows, sift_rs_r3_seg_page_mask_live};
use crate::posting_api::{
    CSiftPostingCursor, sift_post_cursor, sift_post_open, sift_post_open_uncached,
    sift_post_window_bound, sift_post_window_seek,
};
use crate::posting_tf_api::{sift_post_block_tf, sift_post_bounds, sift_post_group_all_tf1};
use crate::query_api::check_r3;
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftDocSBRef, CSiftLive, CSiftLive2HeaderData, CSiftScoreRef,
    CSiftSegment, SIFT_BLK_PAGES, SIFT_MAX_FIELDS, SIFT_SB_PAGES, SIFT_SEG_DIRTY,
    SIFT_SEGFMT_LIVEROWS,
};
use crate::segment::{
    sift_rs_r3_docmap, sift_rs_r3_docref, sift_rs_r3_index_sb, sift_rs_r3_load_sb,
    sift_rs_r3_seg_block_dl, sift_rs_r3_seg_block_field_dl, sift_rs_r3_seg_docs_next,
    sift_rs_r3_seg_nfields,
};
use crate::walk_driver::{
    RsBoundSession, sift_rs_lb_collect, sift_rs_lb_drain, sift_rs_lb_drop, sift_rs_lb_len,
    sift_rs_lb_term,
};
use crate::{SiftBm25, SiftCur, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::{SIFT_BLKS_PER_SB, SIFT_PAGEMASK_WORDS};
use sift_bm25::posting::tf::CGroupBounds;
use sift_bm25::walk_driver::LiveBoundsHost;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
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
pub(super) use crate::dispatch::io::pg_seg_index_nfields_pg;
pub(super) use crate::dispatch::io::{pg_budget_check_label, pg_live2_dead_fields};
use crate::dispatch::io::{pg_live2_bounds_header, pg_live2_bounds_read};
pub(super) use crate::dispatch::io::{
    seg_corrupt_msg, seg_maint_budget, segcache_get, segcache_ready,
};
use crate::dispatch::io::{seg_live_copy, seg_live2_header, seg_sr_release, seg_sr_unlock};
#[inline]
pub(crate) unsafe fn seg_live_of(seg: &CSiftSegment) -> CSiftLive {
    unsafe {
        let h = &*seg.hdr;
        CSiftLive {
            index: seg.index,
            seg_gen: seg.entry.seg_gen,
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
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftPostingCursor {
    unsafe {
        if (*seg).uncached {
            sift_post_open_uncached(&raw mut (*seg).sr, info, mcxt)
        } else {
            sift_post_open(&raw mut (*seg).sr, info, mcxt)
        }
    }
}
/* ---- 1. bm25/livebounds.c ---- */
pub(crate) unsafe fn sift_seg_has_live_bounds(seg: *mut CSiftSegment) -> bool {
    unsafe {
        if (*seg).fmt < SIFT_SEGFMT_LIVEROWS || ((*seg).entry.flags & SIFT_SEG_DIRTY) == 0 {
            return false;
        }
        let mut l2 = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_r3_live2(&mut *seg, &mut l2, &mut eb);
        check_r3(st, &eb);
        if !(*l2).bounds_loaded {
            let l = seg_live_of(&*seg);
            let mut n = 0u32;
            let st2 = pg_live2_bounds_read(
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
pub(crate) unsafe fn sift_seg_apply_live_bounds(
    seg: *mut CSiftSegment,
    post_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    unsafe {
        if !sift_seg_has_live_bounds(seg) {
            return false;
        }
        let mut l2 = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_r3_live2(&mut *seg, &mut l2, &mut eb);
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
    cx: *mut sift_abi::HostMemCtx,
    termcx: *mut sift_abi::HostMemCtx,
    sess: *mut RsBoundSession,
    pc: *mut CSiftPostingCursor,
    cur: *mut SiftCur,
    gb: *const CGroupBounds,
    ngb: c_int,
    dc: CSiftDocChunk,
    bm: SiftBm25,
    blk_tf: *mut u8,
    tfcap: u32,
    cur_grp: *const SiftGrp,
    dl: [*const u16; SIFT_BLK_PAGES],
    zero: [u16; SIFT_OFFMASK_WORDS * 64],
}
unsafe extern "C" fn lb_drop_void(p: *mut c_void) {
    unsafe { sift_rs_lb_drop(p.cast::<RsBoundSession>()) };
}
unsafe fn sb_dirty_blocks_status(
    seg: *mut CSiftSegment,
    dm: *mut CDocMap,
    i: i64,
    out: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = CSiftDocSBRef::default();
        crate::try_status!(sift_rs_r3_docref(seg, dm, i as u32, &mut r, eb));
        let sb = r.sb;
        crate::try_status!(sift_rs_r3_load_sb(&mut *seg, &mut *dm, i, eb));
        crate::try_status!(sift_rs_r3_index_sb(&mut *seg, &mut *dm, eb));
        let mut rows = ptr::null();
        crate::try_status!(sift_rs_r3_live2_rows(&mut *seg, sb, &mut rows, eb));
        let pages_match = if rows.is_null() {
            false
        } else {
            let (rp, dp) = ((*rows).pages, (*dm).pagemask);
            rp[..dp.len()] == dp[..] && rp[dp.len()..].iter().all(|&w| w == 0)
        };
        if !pages_match {
            let msg = format!("The live rows of SB {sb} are not those of its pages.\0");
            return seg_corrupt_msg((*seg).index, (*seg).entry.seg_gen, msg.as_ptr().cast(), eb);
        }
        let mut has_row = [false; SIFT_SB_PAGES];
        for (p, hr) in has_row.iter_mut().enumerate() {
            *hr = !(*(*dm).ix).rows[p].is_null();
        }
        *out = sift_rs_sb_dirty_blocks(
            has_row.as_ptr(),
            (*(*dm).ix).maskidx.as_ptr(),
            opt_slice((*dm).om, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS),
            opt_slice((*rows).off, ((*dm).np as usize) * ((*rows).w as usize)),
            (*rows).w as usize,
        );
        SiftStatus::Ok
    }
}
impl LiveBoundsHost for BoundScan {
    fn docref_sb(&mut self, i: i64) -> Result<u32, SiftError> {
        let mut r = CSiftDocSBRef::default();
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dm` are valid.
        let st = unsafe { sift_rs_r3_docref(self.seg, self.dm, i as u32, &mut r, &mut eb) };
        lb_err(st, &eb)?;
        Ok(r.sb)
    }

    fn read_dirty_chunk(&mut self, base: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.live` and `dst` are valid.
        let st = unsafe {
            seg_live_copy(
                &raw const self.live,
                live2_dirty_start(&self.h) + base,
                dst.len(),
                dst.as_mut_ptr(),
                &mut eb,
            )
        };
        lb_err(st, &eb)
    }

    fn sb_dirty_blocks(&mut self, i: i64) -> Result<u32, SiftError> {
        let mut out = 0u32;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dm` are valid.
        let st = unsafe { sb_dirty_blocks_status(self.seg, self.dm, i, &mut out, &mut eb) };
        lb_err(st, &eb)?;
        Ok(out)
    }

    fn release_sr(&mut self) {
        // SAFETY: `self.seg` is valid.
        unsafe { seg_sr_release(&raw mut (*self.seg).sr) };
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }

    fn peek_gid(&mut self, target_sb: u32) -> Result<u32, SiftError> {
        // SAFETY: `self.cur` is valid during term tightening.
        Ok(unsafe { sift_cur_peek_gid(self.cur, target_sb) })
    }

    fn lookup_disk_bounds(
        &mut self,
        gid: u32,
        wpos: &mut u32,
        out: &mut [u8; SIFT_BLKS_PER_SB],
    ) -> Result<bool, SiftError> {
        // SAFETY: `self.gb` or `self.pc` is valid during term tightening.
        unsafe {
            if !self.gb.is_null() {
                let gbs = opt_slice(self.gb, self.ngb.max(0) as usize);
                if let Ok(idx) = gbs.binary_search_by_key(&gid, |g| g.gid) {
                    out.copy_from_slice(&gbs[idx].blk_bound);
                    return Ok(true);
                }
                return Ok(false);
            }
            *wpos = sift_post_window_seek(self.pc, *wpos, gid);
            if *wpos < (self.ngb as u32) {
                let wb = &*sift_post_window_bound(self.pc, *wpos);
                if wb.gid == gid {
                    out.copy_from_slice(&wb.blk_bound);
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }

    fn seek_and_load_docs(&mut self, gid: u32) -> Result<bool, SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.cur` and `self.seg` are valid.
        unsafe {
            self.cur_grp = sift_seek(self.cur, gid);
            seg_sr_unlock(&raw mut (*self.seg).sr);
            if self.cur_grp.is_null() {
                return Ok(false);
            }
            let mut has = false;
            let st = sift_rs_r3_seg_docs_next(self.seg, gid, &raw mut self.dc, &mut has, &mut eb);
            lb_err(st, &eb)?;
            Ok(has && self.dc.sb == gid)
        }
    }

    fn grp_data(&self) -> ([u64; SIFT_PAGEMASK_WORDS], usize, &[u8]) {
        // SAFETY: `self.cur_grp` is non-null after `seek_and_load_docs` returns `Ok(true)`.
        unsafe {
            let g = &*self.cur_grp;
            let np: usize = g.pages.iter().map(|w| w.count_ones() as usize).sum();
            (g.pages, g.w as usize, opt_slice(g.off, np * (g.w as usize)))
        }
    }

    fn page_mask_live(
        &mut self,
        page: i32,
        mask: &mut [u64; SIFT_OFFMASK_WORDS],
    ) -> Result<bool, SiftError> {
        let mut cnt = 0;
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dc` are valid.
        let st = unsafe {
            sift_rs_r3_seg_page_mask_live(
                self.seg,
                &self.dc,
                page,
                mask.as_mut_ptr(),
                &mut cnt,
                &mut eb,
            )
        };
        lb_err(st, &eb)?;
        Ok(cnt != 0)
    }

    fn group_all_tf1(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.pc` is valid.
        Ok(unsafe { sift_post_group_all_tf1(self.pc) })
    }

    fn read_block_tf(&mut self, base: u32, cnt: u32) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: grows `self.blk_tf` in `self.cx` as needed and decodes block TFs.
        unsafe {
            let need = cnt + (SIFT_KERN_PAD as u32);
            if need > self.tfcap {
                let ncap = need.max(if self.tfcap != 0 {
                    self.tfcap * 2
                } else {
                    1024
                });
                let mut nb = ptr::null_mut();
                let st = if self.blk_tf.is_null() {
                    pg_alloc(self.cx, ncap as usize, false, false, &mut nb, &mut eb)
                } else {
                    pg_repalloc(self.blk_tf.cast(), ncap as usize, false, &mut nb, &mut eb)
                };
                lb_err(st, &eb)?;
                self.blk_tf = nb.cast::<u8>();
                self.tfcap = ncap;
            }
            sift_post_block_tf(self.pc, base, cnt, self.blk_tf);
        }
        Ok(())
    }

    fn load_block_dl(&mut self, blk: i32, live_pages: u32, field: i32) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.seg` and `self.dc` are valid.
        let st = unsafe {
            if field >= 0 {
                sift_rs_r3_seg_block_field_dl(
                    self.seg,
                    &self.dc,
                    blk,
                    live_pages,
                    field,
                    self.dl.as_mut_ptr(),
                    &mut eb,
                )
            } else {
                sift_rs_r3_seg_block_dl(
                    self.seg,
                    &self.dc,
                    blk,
                    live_pages,
                    self.dl.as_mut_ptr(),
                    &mut eb,
                )
            }
        };
        lb_err(st, &eb)
    }

    fn row_max_bound(
        &self,
        pg: usize,
        tm: &[u64; SIFT_OFFMASK_WORDS],
        tmc: &[u64; SIFT_OFFMASK_WORDS],
        all_tf1: bool,
        max_q: u8,
        cur_bound: u8,
        rank: &mut u32,
    ) -> u8 {
        let drow = if !self.dl[pg].is_null() {
            self.dl[pg]
        } else {
            self.zero.as_ptr()
        };
        let tf = if all_tf1 { ptr::null() } else { self.blk_tf };
        // SAFETY: `self.bm`, `tm`, `tmc`, `tf`, `drow`, and `rank` are valid.
        unsafe {
            sift_bm25_row_max_bound(
                &self.bm,
                tm.as_ptr(),
                tmc.as_ptr(),
                tf,
                drow,
                max_q,
                cur_bound,
                rank,
            )
        }
    }
}
unsafe extern "C" fn bound_term_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    let bs = arg.cast::<BoundScan>();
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
        let mut eb = SiftErrBuf::default();
        let sess = (*bs).sess;
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_lb_term(&mut *sess, &mut *bs, (*info).post_off, (*info).df, field)
        });
        seg_sr_release(&raw mut (*(*bs).seg).sr);
        pg_mcxt_reset((*bs).termcx);
        check_r3(st, &eb);
        if let Err(ist) = check_interrupts(&mut eb) {
            check_r3(ist, &eb);
        }
        true
    }
}
pub(crate) unsafe fn sift_seg_refresh_bounds(seg: *mut CSiftSegment, ref_p: *const CSiftScoreRef) {
    unsafe {
        if (*seg).fmt < SIFT_SEGFMT_LIVEROWS {
            return;
        }
        let l = seg_live_of(&*seg);
        let mut h = CSiftLive2HeaderData::default();
        let mut bh = CSiftLive2BoundsHdr::default();
        let mut has_bh = false;
        let mut eb = SiftErrBuf::default();
        check_r3(seg_live2_header(&l, &mut h, &mut eb), &eb);
        check_r3(
            pg_live2_bounds_header(&l, &h, &mut bh, &mut has_bh, &mut eb),
            &eb,
        );
        if !has_bh || bh.ndead == h.ndead {
            return;
        }
        let cx = host_mcxt_create_checked(pg_mcxt_current(), c"sift live bounds refresh", false);
        let mut termcx = ptr::null_mut();
        let st_tcx = pg_mcxt_create(
            cx,
            c"sift live bounds term".as_ptr(),
            false,
            &mut termcx,
            &mut eb,
        );
        if st_tcx != SiftStatus::Ok {
            pg_mcxt_delete(cx);
            check_r3(st_tcx, &eb);
        }
        let mut dm = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(&mut *seg, &mut dm, &mut eb), &eb);
        let mut nf: c_int = 0;
        check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
        let mut l2 = ptr::null_mut();
        check_r3(sift_rs_r3_live2(&mut *seg, &mut l2, &mut eb), &eb);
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
            dc: FromZeros::new_zeroed(),
            bm: SiftBm25::default(),
            blk_tf: ptr::null_mut(),
            tfcap: 0,
            cur_grp: ptr::null(),
            dl: [ptr::null(); SIFT_BLK_PAGES],
            zero: [0u16; SIFT_OFFMASK_WORDS * 64],
        };
        let mut ndirty: u32 = 0;
        let st_col = crate::guard::run_ffi(&mut eb, || {
            let (sess, nd) = sift_rs_lb_collect(
                &mut bs,
                bh.cap.min(SIFT_LIVE2_BOUNDS_MAX),
                i64::from((*dm).nsb),
                (*(*seg).hdr).sb_lo,
                u64::from(h.nsb).div_ceil(8),
            )?;
            bs.sess = sess;
            ndirty = nd;
            Ok(())
        });
        if st_col != SiftStatus::Ok {
            pg_mcxt_delete(cx);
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
        let nout = sift_rs_lb_len(&*bs.sess);
        let mut entries: *mut SiftLive2BoundEntryC = ptr::null_mut();
        if nout > 0 {
            let mut eraw = ptr::null_mut();
            let st_e = pg_alloc(
                cx,
                (nout as usize) * size_of::<SiftLive2BoundEntryC>(),
                false,
                false,
                &mut eraw,
                &mut eb,
            );
            if st_e != SiftStatus::Ok {
                pg_mcxt_delete(cx);
                check_r3(st_e, &eb);
            }
            entries = eraw.cast::<SiftLive2BoundEntryC>();
            sift_rs_lb_drain(&mut *bs.sess, entries.cast());
        }
        let st_set =
            crate::dispatch::io::pg_live2_set_bounds(&l, &h, entries, nout, h.ndead, &mut eb);
        (*l2).bounds_loaded = false;
        (*l2).rok = false;
        seg_sr_release(&raw mut (*seg).sr);
        pg_mcxt_delete(cx);
        check_r3(st_set, &eb);
    }
}
