use super::{seg_live_of, seg_post_open_local};
use crate::SiftBm25;
use crate::bitmap_api::{cur_seek as sift_seek, sift_cur_peek_gid};
use crate::bmw128::SiftLive2BoundEntryC;
use crate::consts::{SIFT_FIELD_BASE, SIFT_KERN_PAD, SIFT_LIVE2_BOUNDS_MAX, SIFT_TERM_INLINE};
use crate::deadkeys::sift_bm25_row_max_bound;
use crate::dispatch::io::{pg_live2_bounds_header, seg_live_copy, seg_live2_header, seg_sr_release, seg_sr_unlock};
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::{check_interrupts_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset};
use crate::liveness::{live_rows_for, live2_rs, seg_page_mask_live_rs};
use crate::posting::PostingSlice;
use crate::posting_api::{CSiftPostingCursor, sift_post_window_bound, sift_post_window_seek};
use crate::posting_tf_api::{post_bounds, sift_post_block_tf, sift_post_group_all_tf1};
use crate::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftLive, CSiftLive2HeaderData, CSiftScoreRef, CSiftSegment, SIFT_BLK_PAGES, SIFT_SB_PAGES,
};
use crate::seg_abi::{GroupPages, OffsetMask};
use crate::segment::{
    docmap_rs, docref_rs, field_block, index_sb_rs, load_sb_rs, seg_block_dl_rs, seg_docs_next_rs, seg_nfields_rs,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::SIFT_BLKS_PER_SB;
use sift_bm25::posting::tf::CGroupBounds;
use sift_bm25::walk_driver::{DirtyBlocks, LiveBoundsHost, collect_dirty_sbs, tighten_term_bounds};
use sift_bm25::walk_verify::{BoundHeap, sb_dirty_blocks};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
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
struct DirtyScan<'a> {
    seg: &'a mut CSiftSegment,
    live: CSiftLive,
    h: CSiftLive2HeaderData,
}
struct BoundScan<'a> {
    seg: &'a mut CSiftSegment,
    pc: &'a mut CSiftPostingCursor,
    gb: Option<PostingSlice<CGroupBounds>>,
    dc: CSiftDocChunk,
    bm: SiftBm25,
    blk_tf: &'a mut Vec<u8>,
    dl: [*const u16; SIFT_BLK_PAGES],
}
unsafe fn sb_dirty_blocks_res(seg: &mut CSiftSegment, dm: &mut CDocMap, i: i64) -> Result<u32, SiftError> {
    unsafe {
        let r = docref_rs(&mut *seg, dm, i as u32)?;
        let sb = r.sb;
        load_sb_rs(&mut *seg, dm, i)?;
        index_sb_rs(&mut *seg, dm)?;
        let rows = live_rows_for(seg, sb, &dm.pagemask)?;
        let ix = &*dm.ix;
        let mut has_row = [false; SIFT_SB_PAGES];
        for (p, hr) in has_row.iter_mut().enumerate() {
            *hr = !ix.rows[p].is_null();
        }
        Ok(sb_dirty_blocks(
            &has_row,
            &ix.maskidx,
            opt_slice(dm.om, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS),
            opt_slice(rows.off, (dm.np.max(0) as usize) * (rows.w as usize)),
            rows.w as usize,
        ))
    }
}
impl DirtyBlocks for DirtyScan<'_> {
    fn docref_sb(&mut self, i: i64) -> Result<u32, SiftError> {
        unsafe {
            let dm = core::ptr::from_mut(docmap_rs(self.seg)?);
            docref_rs(self.seg, &mut *dm, i as u32)
        }
        .map(|r| r.sb)
    }

    fn read_dirty_chunk(&mut self, base: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        seg_live_copy(&self.live, live2_dirty_start(&self.h) + base, dst)
    }

    fn sb_dirty_blocks(&mut self, i: i64) -> Result<u32, SiftError> {
        unsafe {
            let dm = core::ptr::from_mut(docmap_rs(self.seg)?);
            sb_dirty_blocks_res(self.seg, &mut *dm, i)
        }
    }

    fn release_sr(&mut self) {
        seg_sr_release(&mut self.seg.sr);
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_err()
    }
}
impl LiveBoundsHost for BoundScan<'_> {
    fn peek_gid(&mut self, target_sb: u32) -> Result<u32, SiftError> {
        Ok(unsafe { sift_cur_peek_gid(&mut self.pc.cur, target_sb) })
    }

    fn lookup_disk_bounds(
        &mut self,
        gid: u32,
        wpos: &mut u32,
        out: &mut [u8; SIFT_BLKS_PER_SB],
    ) -> Result<bool, SiftError> {
        // SAFETY: `self.gb` or `self.pc` is valid during term tightening.
        unsafe {
            if let Some(gbs) = &self.gb {
                if let Ok(idx) = gbs.binary_search_by_key(&gid, |g| g.gid) {
                    out.copy_from_slice(&gbs[idx].blk_bound);
                    return Ok(true);
                }
                return Ok(false);
            }
            *wpos = sift_post_window_seek(self.pc, *wpos, gid);
            if *wpos < self.pc.ng {
                let wb = sift_post_window_bound(self.pc, *wpos);
                if wb.gid == gid {
                    out.copy_from_slice(&wb.blk_bound);
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }

    fn seek_and_load_docs(&mut self, gid: u32) -> Result<bool, SiftError> {
        unsafe {
            let found = sift_seek(&mut self.pc.cur, gid).is_some();
            seg_sr_unlock(&mut self.seg.sr);
            if !found {
                return Ok(false);
            }
            let has = seg_docs_next_rs(self.seg, gid, &mut self.dc)?;
            Ok(has && self.dc.sb == gid)
        }
    }

    fn grp_data(&self) -> (GroupPages, usize, &[u8]) {
        unsafe {
            let g = &self.pc.cur.g;
            let np: usize = g.pages.iter().map(|w| w.count_ones() as usize).sum();
            (g.pages, g.w as usize, opt_slice(g.off, np * (g.w as usize)))
        }
    }

    fn page_mask_live(&mut self, page: i32, mask: &mut OffsetMask) -> Result<bool, SiftError> {
        let cnt = unsafe { seg_page_mask_live_rs(self.seg, &self.dc, page as usize, mask)? };
        Ok(cnt != 0)
    }

    fn group_all_tf1(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.pc` is valid.
        Ok(unsafe { sift_post_group_all_tf1(self.pc) })
    }

    fn read_block_tf(&mut self, base: u32, cnt: u32) -> Result<(), SiftError> {
        self.blk_tf.resize(cnt as usize + SIFT_KERN_PAD, 0);
        unsafe {
            let dst = crate::guard::opt_slice_mut(self.blk_tf.as_mut_ptr().cast(), self.blk_tf.len());
            sift_post_block_tf(self.pc, base, cnt, dst);
        }
        Ok(())
    }

    fn load_block_dl(&mut self, blk: i32, live_pages: u32, field: i32) -> Result<(), SiftError> {
        unsafe {
            let rows = if field >= 0 {
                field_block(self.seg, &self.dc, blk as usize, live_pages, field as usize)?
            } else {
                seg_block_dl_rs(self.seg, &self.dc, blk as usize, live_pages)?
            };
            for (dst, row) in self.dl.iter_mut().zip(rows) {
                *dst = row.map_or(ptr::null(), <[u16]>::as_ptr);
            }
            Ok(())
        }
    }

    fn row_max_bound(
        &self,
        pg: usize,
        tm: &OffsetMask,
        tmc: &OffsetMask,
        all_tf1: bool,
        max_q: u8,
        cur_bound: u8,
        rank: &mut u32,
    ) -> u8 {
        const ZERO: [u16; SIFT_OFFMASK_WORDS * 64] = [0; SIFT_OFFMASK_WORDS * 64];
        let drow = if !self.dl[pg].is_null() {
            unsafe { crate::guard::opt_slice(self.dl[pg], SIFT_OFFMASK_WORDS * 64) }
        } else {
            &ZERO
        };
        let tf = (!all_tf1).then_some(self.blk_tf.as_slice());
        // SAFETY: `self.bm`, `tm`, `tmc`, `tf`, `drow`, and `rank` are valid.
        unsafe { sift_bm25_row_max_bound(&self.bm, tm, tmc, tf, drow, max_q, cur_bound, rank) }
    }
}
pub(crate) unsafe fn sift_seg_refresh_bounds(seg: &mut CSiftSegment, score: &CSiftScoreRef) -> Result<(), SiftError> {
    unsafe {
        let live = seg_live_of(seg);
        let h = seg_live2_header(&live)?;
        let Some(bh) = pg_live2_bounds_header(&live, &h)?.filter(|bh| bh.ndead != h.ndead) else {
            return Ok(());
        };
        let nsb = i64::from(docmap_rs(seg)?.nsb);
        let sb_lo = seg.header().sb_lo;
        (*live2_rs(seg)?).rok = false;
        let dirty = collect_dirty_sbs(&mut DirtyScan { seg, live, h }, nsb, sb_lo, u64::from(h.nsb).div_ceil(8))?;
        let mut heap = BoundHeap::new(bh.cap.min(SIFT_LIVE2_BOUNDS_MAX) as usize);
        if !dirty.is_empty() {
            let nf = seg_nfields_rs(seg)?;
            let termcx = mcxt_create(pg_mcxt_current().as_ref(), c"sift live bounds term", false)?;
            let mut tf = Vec::new();
            let dict = &mut *seg.dict;
            let result = dict.scan(None, None, |term, info| {
                if (info.flags & SIFT_TERM_INLINE) != 0 || info.df == 0 {
                    return Ok(true);
                }
                let field = match term.first() {
                    Some(&b) if is_field_term(b, nf) => c_int::from(b - SIFT_FIELD_BASE),
                    _ => -1,
                };
                let avgdl = if field >= 0 { sift_seg_field_avgdl_ref(seg, field) } else { seg.header().avgdl_ref };
                let pc = &mut *seg_post_open_local(seg, info, termcx.as_ref());
                let mut scan = BoundScan {
                    seg,
                    gb: post_bounds(pc),
                    pc,
                    dc: FromZeros::new_zeroed(),
                    bm: SiftBm25 {
                        k1: score.k1,
                        b: score.b,
                        avgdl: if avgdl <= 0.0 { 1.0 } else { avgdl },
                        c0: 0.0,
                        c1: 0.0,
                    },
                    blk_tf: &mut tf,
                    dl: [ptr::null(); SIFT_BLK_PAGES],
                };
                let result = tighten_term_bounds(&mut scan, &dirty, info.post_off, info.df, field, &mut heap);
                seg_sr_release(&mut seg.sr);
                pg_mcxt_reset(termcx.as_ref());
                result?;
                check_interrupts_err()?;
                Ok(true)
            });
            pg_mcxt_delete(termcx.as_ref());
            result?;
        }
        let entries: Vec<_> = heap
            .drain_sorted()
            .into_iter()
            .map(|entry| SiftLive2BoundEntryC {
                post_off: entry.post_off,
                sb: entry.sb,
                pad: entry.pad,
                blk: core::array::from_fn(|i| entry.blk[i]),
            })
            .collect();
        let result = crate::dispatch::host_try(|| {
            crate::bm25::sift_live2_set_bounds(
                &*ptr::from_ref(&live).cast(),
                &*ptr::from_ref(&h).cast(),
                opt_slice(entries.as_ptr().cast(), entries.len()),
                h.ndead,
            )
        });
        let l2 = &mut *live2_rs(seg)?;
        l2.bounds_loaded = false;
        l2.rok = false;
        seg_sr_release(&mut seg.sr);
        result
    }
}
