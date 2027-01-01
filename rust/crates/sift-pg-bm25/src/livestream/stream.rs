use crate::SiftCur;
use crate::bitmap_api::cur_next;
use crate::fielddl_api::{
    sift_seg_doc_field_dl, sift_seg_doc_fields, sift_seg_index_nfields, sift_seg_legacy_field_dl,
};
use crate::livebounds_api::seg_post_open;
use crate::pos_api::{CSiftPosReader, sift_post_pos_next, sift_post_pos_reader};
use crate::posting_api::CSiftPostingCursor;
use crate::posting_tf_api::sift_post_group_tf;
use crate::seg_abi::{GroupPages, OffsetMask};
use sift_bm25::segment::batch::Positions;
use sift_bm25::segment::batch::{DocBatch, PostingBatch};
use sift_pg_base::guard::opt_slice;
pub(crate) trait SegmentSink {
    fn field_posting_dl(&self) -> bool;
    fn docs(&mut self, docs: DocBatch<'_>) -> Result<(), SiftError>;
    fn term(&mut self, term: &[u8], info: &SiftTermInfo) -> Result<(), SiftError>;
    fn postings(&mut self, batch: PostingBatch<'_>) -> Result<(), SiftError>;
}
use super::doccache::{doccache_init_rs, docset_init_rs, sbdocs_dl_rs, sbdocs_get_rs};
use super::{
    CSiftSegReaders, CStream, CStreamWork, STREAM_POS_KEEP, STREAM_POSTINGS, STREAM_SLICE_PAGES, STREAM_SLICES,
};
use crate::SiftTermInfo;
use crate::host::{
    alloc_typed, check_interrupts_err, mcxt_create, pg_alloc_res, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset,
    repalloc_res,
};
use crate::liveness::{seg_live_count_rs, seg_page_live_rs};
use crate::seg_abi::{
    CSBDocs, CSiftDocChunk, CSiftSegment, SIFT_BLK_PAGES, SIFT_FIELD_BASE, SIFT_KERN_PAD, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY, SIFT_SEGFMT_FIELDDL, SIFT_TERM_POS, sift_field_term, sift_key_block,
};
use crate::segment::{seg_block_field_dl_rs, seg_docs_next_rs, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
pub(super) unsafe fn work_new_rs(mcxt: Option<&sift_abi::HostMemCtx>) -> Result<*mut CStreamWork, SiftError> {
    unsafe {
        let cxt = mcxt_create(mcxt, c"sift stream work", true)?;
        let res = (|| -> Result<*mut CStreamWork, SiftError> {
            let raw = alloc_typed::<CStreamWork>(cxt.as_ref(), 1, true, false)?;
            let w = &mut *raw;
            w.cxt = cxt;
            w.tcxt = mcxt_create(cxt.as_ref(), c"sift stream term", false)?;
            Ok(raw)
        })();
        if res.is_err() {
            pg_mcxt_delete(cxt);
        }
        res
    }
}
unsafe fn regrow_in<T>(
    cxt: Option<&sift_abi::HostMemCtx>,
    ptr_ref: &mut *mut T,
    bytes: usize,
    huge: bool,
) -> Result<(), SiftError> {
    let nb = unsafe {
        if (*ptr_ref).is_null() {
            pg_alloc_res::<T>(cxt, bytes, false, huge)?
        } else {
            repalloc_res(*ptr_ref, bytes, huge)?
        }
    };
    *ptr_ref = nb;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn stream_slice_add(
    s: &mut CStream,
    g: &SiftGrp,
    e: &CSBDocs,
    w_idx: usize,
    rank: u32,
    group_rank: u32,
    pr: *mut CSiftPosReader,
    mut sink: Option<&mut dyn SegmentSink>,
) -> Result<u32, SiftError> {
    unsafe {
        let mut mask = GroupPages::default();
        let word = (w_idx * STREAM_SLICE_PAGES) / 64;
        let bit_shift = (w_idx * STREAM_SLICE_PAGES) % 64;
        let slice_bits = ((1u64 << STREAM_SLICE_PAGES) - 1) << bit_shift;
        mask[word] = g.pages[word] & slice_bits;
        if mask[word] == 0 {
            return Ok(0);
        }
        let sw = &mut *s.w;
        let cnt = crate::chunk::sift_grp_count_mask(g, mask.as_ptr()) as u32;
        if cnt > sw.tcap {
            sw.tcap = cnt.max(256u32.max(sw.tcap.saturating_mul(2))).min(STREAM_POSTINGS);
            regrow_in(sw.cxt.as_ref(), &mut sw.tids, (sw.tcap as usize) * size_of::<u64>(), false)?;
        }
        let k = crate::chunk::sift_grp_tids(g, mask.as_ptr(), sw.tids);
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if k > 0 && s.field >= 0 {
            seg_docs_rs(&mut *s.seg, g.gid, &mut dc)?;
        }
        if s.n + k > sw.pcap {
            sw.pcap = (s.n + k).max(256u32.max(sw.pcap.saturating_mul(2))).min(STREAM_POSTINGS);
            let cap = sw.pcap as usize;
            regrow_in(sw.cxt.as_ref(), &mut sw.keys, cap * size_of::<u64>(), false)?;
            regrow_in(sw.cxt.as_ref(), &mut sw.tf, cap, false)?;
            regrow_in(sw.cxt.as_ref(), &mut sw.dl, cap * size_of::<u16>(), false)?;
            regrow_in(sw.cxt.as_ref(), &mut sw.plen, cap * size_of::<u32>(), false)?;
        }
        let mut fdl_row: *const u16 = ptr::null();
        let mut field_page = -1i32;
        for j in 0..k {
            let tid = *sw.tids.add(j as usize);
            let mut dl = sbdocs_dl_rs(&s.dc, e, tid)?;
            let mut rlen = 0u32;
            let rec = if !pr.is_null() { sift_post_pos_next(pr, &raw mut rlen) } else { ptr::null() };
            if dl == 0 {
                continue;
            }
            if !rec.is_null() {
                let ulen = rlen as usize;
                if s.poslen + ulen > sw.poscap {
                    sw.poscap = (s.poslen + ulen).max(1024usize.max(sw.poscap.saturating_mul(2)));
                    regrow_in(sw.cxt.as_ref(), &mut sw.pos, sw.poscap, true)?;
                }
                if ulen > 0 {
                    sift_pg_base::guard::copy_opt(rec, sw.pos.add(s.poslen), ulen);
                }
                s.poslen += ulen;
                *sw.plen.add(s.n as usize) = rlen;
            } else if sink.is_none() {
                *sw.plen.add(s.n as usize) = group_rank + rank + j;
            }
            *sw.keys.add(s.n as usize) = tid;
            *sw.tf.add(s.n as usize) = *sw.gtf.add((rank + j) as usize);
            if s.field >= 0 {
                let page = (sift_key_block(tid) as usize) & (SIFT_SB_PAGES - 1);
                let off = (tid & 0xFFFF) as usize - 1;
                if !s.legacy.is_null() {
                    dl = sift_seg_doc_field_dl(s.seg, &raw const dc, page as i32, off as i32, s.legacy, s.nf, s.field);
                } else {
                    if page as i32 != field_page {
                        let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
                        let pg = page % SIFT_BLK_PAGES;
                        seg_block_field_dl_rs(
                            &mut *s.seg,
                            &dc,
                            page / SIFT_BLK_PAGES,
                            1u32 << pg,
                            s.field as usize,
                            rows.as_mut_ptr(),
                        )?;
                        fdl_row = rows[pg];
                        field_page = page as i32;
                    }
                    dl = *fdl_row.add(off);
                }
            }
            *sw.dl.add(s.n as usize) = dl;
            s.n += 1;
            if s.poslen >= STREAM_POS_KEEP
                && let Some(out) = sink.as_deref_mut()
            {
                flush_postings(sw, &mut s.n, &mut s.poslen, true, out)?;
            }
        }
        Ok(k)
    }
}
unsafe fn flush_postings(
    sw: &CStreamWork,
    count: &mut u32,
    bytes: &mut usize,
    haspos: bool,
    sink: &mut dyn SegmentSink,
) -> Result<(), SiftError> {
    let n = *count as usize;
    if n != 0 {
        // SAFETY: stream_slice_add initialized n parallel entries and bytes of position records.
        let batch = unsafe {
            PostingBatch {
                keys: opt_slice(sw.keys, n),
                tf: opt_slice(sw.tf, n),
                lengths: opt_slice(sw.dl, n),
                positions: haspos
                    .then(|| Positions { records: opt_slice(sw.pos, *bytes), lengths: opt_slice(sw.plen, n) }),
            }
        };
        sink.postings(batch)?;
        *count = 0;
        *bytes = 0;
    }
    Ok(())
}
pub(super) unsafe fn stream_group_tf(
    s: &mut CStream,
    pc: *mut CSiftPostingCursor,
    g: &SiftGrp,
) -> Result<(), SiftError> {
    unsafe {
        let k = crate::chunk::sift_grp_count(g) as u32;
        let sw = &mut *s.w;
        if k > sw.gcap {
            sw.gcap = k.max(256u32.max(sw.gcap.saturating_mul(2))).min(STREAM_POSTINGS);
            regrow_in(sw.cxt.as_ref(), &mut sw.gtf, (sw.gcap as usize) + SIFT_KERN_PAD, false)?;
        }
        sift_post_group_tf(pc, sw.gtf);
    }
    Ok(())
}
#[inline]
unsafe fn cur_next_grp(cur: *mut SiftCur) -> Option<*const SiftGrp> {
    let g = unsafe { cur_next(cur) };
    (!g.is_null()).then_some(g)
}
pub(super) unsafe fn stream_live_count(s: &mut CStream, pc: *mut CSiftPostingCursor) -> Result<u64, SiftError> {
    let mut live = 0u64;
    unsafe {
        let cur = crate::posting_api::sift_post_cursor(pc);
        while let Some(g) = cur_next_grp(cur) {
            let gr = &*g;
            live += if seg_sb_dirty_rs(&mut *s.seg, gr.gid)? {
                seg_live_count_rs(&mut *s.seg, gr, gr.pages.as_ptr())?
            } else {
                u64::from(crate::chunk::sift_grp_count(gr) as u32)
            };
        }
        crate::posting_tf_api::sift_post_rewind(pc);
    }
    Ok(live)
}
unsafe fn stream_term(
    s: &mut CStream,
    sink: &mut dyn SegmentSink,
    tbytes: &[u8],
    info: &SiftTermInfo,
) -> Result<bool, SiftError> {
    unsafe {
        let pc = seg_post_open(&mut *s.seg, info, (*s.w).tcxt.as_ref(), true);
        let mut live = *info;
        let haspos = (live.flags & SIFT_TERM_POS) != 0;
        let buffered = s.dirty && !haspos && live.df <= STREAM_POSTINGS;
        let pr = if haspos {
            sift_post_pos_reader(pc.cast(), crate::host::context_ptr((*s.w).tcxt.as_ref()))
        } else {
            ptr::null_mut()
        };
        s.field = if sink.field_posting_dl() && sift_field_term(tbytes[0], s.nf.max(0) as usize) {
            c_int::from(tbytes[0] - SIFT_FIELD_BASE)
        } else {
            -1
        };
        if s.dirty && !buffered {
            live.df = stream_live_count(s, pc)? as u32;
        }
        if !buffered && live.df > 0 {
            sink.term(tbytes, &live)?;
        }
        if buffered || live.df > 0 {
            let cur = crate::posting_api::sift_post_cursor(pc);
            while let Some(g_ptr) = cur_next_grp(cur) {
                let g = &*g_ptr;
                let docs = &*sbdocs_get_rs(&mut s.dc, g.gid)?;
                stream_group_tf(s, pc, g)?;
                let mut rank = 0u32;
                for w_idx in 0..STREAM_SLICES {
                    rank += stream_slice_add(s, g, docs, w_idx, rank, 0, pr, Some(sink))?;
                    if !buffered {
                        flush_postings(&*s.w, &mut s.n, &mut s.poslen, haspos, sink)?;
                    }
                }
            }
        }
        if buffered && s.n > 0 {
            live.df = s.n;
            sink.term(tbytes, &live)?;
            flush_postings(&*s.w, &mut s.n, &mut s.poslen, haspos, sink)?;
        }
        pg_mcxt_reset((*s.w).tcxt);
        check_interrupts_err()?;
        Ok(true)
    }
}
fn flush_docs(
    sink: &mut dyn SegmentSink,
    fields: usize,
    keys: &[u64],
    lengths: &[u16],
    field_lengths: &[u16],
    n: usize,
) -> Result<(), SiftError> {
    sink.docs(DocBatch {
        keys: &keys[..n],
        lengths: &lengths[..n],
        field_lengths: &field_lengths[..n * fields],
        attributes: None,
    })
}
pub(crate) unsafe fn open_pool(budget: usize, depth: c_int) -> Result<core::ptr::NonNull<CSiftSegReaders>, SiftError> {
    unsafe {
        let cur = pg_mcxt_current();
        let raw = alloc_typed::<CSiftSegReaders>(cur.as_ref(), 1, true, false)?;
        let pool = &mut *raw;
        pool.cxt = cur;
        pool.want = depth;
        let dcxt = mcxt_create(cur.as_ref(), c"sift doc cache", true)?;
        docset_init_rs(&mut pool.docs, dcxt.as_ref(), budget, true)?;
        Ok(core::ptr::NonNull::from(pool))
    }
}
pub(crate) unsafe fn stream_segment(
    segment: &mut CSiftSegment,
    budget: usize,
    sink: &mut dyn SegmentSink,
) -> Result<(), SiftError> {
    let seg = core::ptr::from_mut(segment);
    unsafe {
        let cxt = mcxt_create(pg_mcxt_current().as_ref(), c"sift stream", false)?;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = (|| -> Result<(), SiftError> {
            let mut s = <CStream as FromZeros>::new_zeroed();
            s.seg = seg;
            s.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
            doccache_init_rs(&mut s.dc, seg, cxt.as_ref(), budget, ptr::null_mut())?;
            s.nf = sift_seg_index_nfields(seg);
            if s.nf > 0 && (*seg).fmt < SIFT_SEGFMT_FIELDDL {
                s.legacy = sift_seg_legacy_field_dl(seg, s.nf, cxt.as_ref());
            }
            s.w = work_new_rs(cxt.as_ref())?;
            /* Stream live docs */
            let mut keys = [0u64; 1024];
            let mut dl = [0u16; 1024];
            let mut fdl_vec = if s.nf > 0 { vec![0u16; 1024 * (s.nf as usize)] } else { Vec::new() };
            let mut n = 0usize;
            let mut sb = (*(*seg).hdr).sb_lo;
            let sb_hi = (*(*seg).hdr).sb_hi;
            let mut ch = <CSiftDocChunk as FromZeros>::new_zeroed();
            loop {
                if sb > sb_hi || !seg_docs_next_rs(&mut *seg, sb, &mut ch)? {
                    break;
                }
                ch.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
                for p in 0..SIFT_SB_PAGES {
                    if ((ch.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                        continue;
                    }
                    let mut live = OffsetMask::default();
                    let mut row = ptr::null();
                    seg_page_rs(&mut *seg, &ch, p, live.as_mut_ptr(), &raw mut row)?;
                    if ch.dirty {
                        seg_page_live_rs(&mut *seg, &ch, p, live.as_mut_ptr())?;
                    }
                    for (wd, &lw) in live.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                        let mut m = lw;
                        while m != 0 {
                            let o = wd * 64 + m.trailing_zeros() as usize;
                            keys[n] = (u64::from(ch.sb * (SIFT_SB_PAGES as u32) + (p as u32)) << 16) | ((o + 1) as u64);
                            if s.nf > 0 {
                                sift_seg_doc_fields(
                                    &mut *seg,
                                    &raw const ch,
                                    p as i32,
                                    o as i32,
                                    s.legacy,
                                    s.nf,
                                    fdl_vec.as_mut_ptr().add(n * (s.nf as usize)),
                                );
                            }
                            dl[n] = *row.add(o);
                            n += 1;
                            if n == 1024 {
                                flush_docs(sink, s.nf.max(0) as usize, &keys, &dl, &fdl_vec, n)?;
                                n = 0;
                            }
                            m &= m - 1;
                        }
                    }
                }
                check_interrupts_err()?;
                sb = ch.sb + 1;
            }
            if n > 0 {
                flush_docs(sink, s.nf.max(0) as usize, &keys, &dl, &fdl_vec, n)?;
            }
            (*seg).dict_mut().scan(None, None, |term, info| stream_term(&mut s, sink, term, info))?;
            Ok(())
        })();
        drop(_old_mcxt);
        pg_mcxt_delete(cxt);
        res
    }
}
