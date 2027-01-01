use crate::bitmap_api::cur_next;
use crate::fielddl_api::{legacy_row, sift_seg_doc_fields, sift_seg_index_nfields, sift_seg_legacy_field_dl};
use crate::livebounds_api::seg_post_open;
use crate::pos_api::{CSiftPosReader, next_record, sift_post_pos_reader};
use crate::posting_api::CSiftPostingCursor;
use crate::posting_tf_api::sift_post_group_tf;
use crate::seg_abi::{GroupPages, OffsetMask};
use core::mem::MaybeUninit;
use sift_abi::HostMemCtx;
use sift_bm25::segment::batch::Positions;
use sift_bm25::segment::batch::{DocBatch, PostingBatch};
use sift_pg_base::guard::opt_slice_mut;
pub(crate) trait SegmentSink {
    fn field_posting_dl(&self) -> bool;
    fn docs(&mut self, docs: DocBatch<'_>) -> Result<(), SiftError>;
    fn term(&mut self, term: &[u8], info: &SiftTermInfo) -> Result<(), SiftError>;
    fn postings(&mut self, batch: PostingBatch<'_>) -> Result<(), SiftError>;
}
use super::doccache::{CSBDocs, DocSet, Spare};
use super::{
    CStream, Readers, RefCell, STREAM_POS_KEEP, STREAM_POSTINGS, STREAM_SLICE_PAGES, STREAM_SLICES, StreamWork,
};
use crate::SiftTermInfo;
use crate::host::{
    alloc_typed, check_interrupts_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset, repalloc_res,
};
use crate::liveness::{seg_live_count_rs, seg_page_live_rs};
use crate::seg_abi::{
    CSiftDocChunk, CSiftSegment, SIFT_BLK_PAGES, SIFT_FIELD_BASE, SIFT_KERN_PAD, SIFT_SB_PAGES, SIFT_SEG_DIRTY,
    SIFT_SEGFMT_FIELDDL, SIFT_TERM_POS, sift_field_term, sift_key_block,
};
use crate::segment::{field_block, seg_docs_next_rs, seg_docs_rs, seg_page_rs, seg_sb_dirty_rs};
use core::ffi::c_int;

use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
pub(super) unsafe fn work_new_rs(parent: &HostMemCtx) -> Result<&mut StreamWork<'_>, SiftError> {
    unsafe {
        let cxt = mcxt_create(Some(parent), c"sift stream work", true)?;
        let res = (|| {
            let raw = alloc_typed::<StreamWork<'_>>(Some(cxt), 1, false, false)?.as_mut_ptr().cast::<StreamWork<'_>>();
            raw.write(StreamWork {
                cxt,
                tcxt: mcxt_create(Some(cxt), c"sift stream term", false)?,
                next: None,
                tids: &mut [],
                gtf: &mut [],
                keys: &mut [],
                tf: &mut [],
                dl: &mut [],
                plen: &mut [],
                pos: &mut [],
            });
            Ok(&mut *raw)
        })();
        if res.is_err() {
            pg_mcxt_delete(Some(cxt));
        }
        res
    }
}
/// The slice is empty or owns its whole allocation in the work context.
unsafe fn grow<'a, T: Copy>(
    cx: &'a HostMemCtx,
    values: &mut &'a mut [T],
    cap: usize,
    init: T,
    huge: bool,
) -> Result<(), SiftError> {
    unsafe {
        let old = core::mem::take(values);
        let len = old.len();
        let p = if len == 0 {
            alloc_typed::<T>(Some(cx), cap, false, huge)?.as_mut_ptr().cast::<T>()
        } else {
            repalloc_res(
                opt_slice_mut(old.as_mut_ptr().cast(), size_of_val(old)),
                sift_pg_base::pg::checked_array_bytes::<T>(cap)?,
                huge,
            )?
            .as_mut_ptr()
            .cast()
        };
        opt_slice_mut(p.add(len).cast::<MaybeUninit<T>>(), cap - len).fill(MaybeUninit::new(init));
        *values = opt_slice_mut(p, cap);
        Ok(())
    }
}
fn grown(len: usize, need: usize) -> usize {
    need.max(256.max(len * 2)).min(STREAM_POSTINGS as usize)
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn stream_slice_add(
    s: &mut CStream,
    sw: &mut StreamWork<'_>,
    g: &SiftGrp,
    e: &CSBDocs,
    w_idx: usize,
    rank: u32,
    group_rank: u32,
    mut pr: Option<&mut CSiftPosReader>,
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
        let cnt = crate::chunk::sift_grp_count_mask(g, &mask) as usize;
        if cnt > sw.tids.len() {
            let cap = grown(sw.tids.len(), cnt);
            grow(sw.cxt, &mut sw.tids, cap, MaybeUninit::uninit(), false)?;
        }
        let k = crate::chunk::sift_grp_tids(g, Some(&mask), sw.tids);
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        if k > 0 && s.field >= 0 {
            seg_docs_rs(&mut *s.seg, g.gid, &mut dc)?;
        }
        let need = (s.n + k) as usize;
        if need > sw.keys.len() {
            let cap = grown(sw.keys.len(), need);
            grow(sw.cxt, &mut sw.keys, cap, 0, false)?;
            grow(sw.cxt, &mut sw.tf, cap, 0, false)?;
            grow(sw.cxt, &mut sw.dl, cap, 0, false)?;
            grow(sw.cxt, &mut sw.plen, cap, 0, false)?;
        }
        let mut fdl_row: &[u16] = &[];
        let mut field_page = -1i32;
        for j in 0..k {
            let tid = *sw.tids[j as usize].as_ptr();
            let mut dl = e.length(&*s.seg, tid, true)?;
            let rec = pr.as_deref_mut().map(|r| next_record(r)).transpose()?;
            if dl == 0 {
                continue;
            }
            if let Some(rec) = rec {
                let ulen = rec.len();
                if s.poslen + ulen > sw.pos.len() {
                    let cap = (s.poslen + ulen).max(1024.max(sw.pos.len() * 2));
                    grow(sw.cxt, &mut sw.pos, cap, 0, true)?;
                }
                sw.pos[s.poslen..s.poslen + ulen].copy_from_slice(rec);
                s.poslen += ulen;
                sw.plen[s.n as usize] = ulen as u32;
            } else if sink.is_none() {
                sw.plen[s.n as usize] = group_rank + rank + j;
            }
            sw.keys[s.n as usize] = tid;
            sw.tf[s.n as usize] = sw.gtf[(rank + j) as usize];
            if s.field >= 0 {
                let page = (sift_key_block(tid) as usize) & (SIFT_SB_PAGES - 1);
                let off = (tid & 0xFFFF) as usize - 1;
                if s.legacy.bound() {
                    dl = legacy_row(&mut *s.seg, &dc, page as i32, off as i32, &s.legacy, s.nf as usize)
                        [s.field as usize];
                } else {
                    if page as i32 != field_page {
                        let pg = page % SIFT_BLK_PAGES;
                        let rows = field_block(&mut *s.seg, &dc, page / SIFT_BLK_PAGES, 1u32 << pg, s.field as usize)?;
                        fdl_row = rows[pg]
                            .ok_or_else(|| SiftError::corrupt_index("sift: posting has no field length row"))?;
                        field_page = page as i32;
                    }
                    dl = fdl_row[off];
                }
            }
            sw.dl[s.n as usize] = dl;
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
fn flush_postings(
    sw: &StreamWork<'_>,
    count: &mut u32,
    bytes: &mut usize,
    haspos: bool,
    sink: &mut dyn SegmentSink,
) -> Result<(), SiftError> {
    let n = *count as usize;
    if n != 0 {
        sink.postings(PostingBatch {
            keys: &sw.keys[..n],
            tf: &sw.tf[..n],
            lengths: &sw.dl[..n],
            positions: haspos.then(|| Positions { records: &sw.pos[..*bytes], lengths: &sw.plen[..n] }),
        })?;
        *count = 0;
        *bytes = 0;
    }
    Ok(())
}
pub(super) unsafe fn stream_group_tf(
    sw: &mut StreamWork<'_>,
    pc: &mut CSiftPostingCursor<'_>,
    g: &SiftGrp,
) -> Result<(), SiftError> {
    unsafe {
        let k = crate::chunk::sift_grp_count(g) as usize;
        if k + SIFT_KERN_PAD > sw.gtf.len() {
            let cap = grown(sw.gtf.len().saturating_sub(SIFT_KERN_PAD), k) + SIFT_KERN_PAD;
            grow(sw.cxt, &mut sw.gtf, cap, 0, false)?;
        }
        sift_post_group_tf(pc, sw.gtf.as_mut_ptr());
    }
    Ok(())
}
pub(super) unsafe fn stream_live_count(s: &mut CStream, pc: &mut CSiftPostingCursor<'_>) -> Result<u64, SiftError> {
    let mut live = 0u64;
    unsafe {
        let cur = crate::posting_api::sift_post_cursor(pc);
        while let Some(gr) = cur_next(&mut *cur) {
            live += if seg_sb_dirty_rs(&mut *s.seg, gr.gid)? {
                seg_live_count_rs(&mut *s.seg, gr, &gr.pages)?
            } else {
                u64::from(crate::chunk::sift_grp_count(gr) as u32)
            };
        }
        crate::posting_tf_api::post_rewind(pc);
    }
    Ok(live)
}
unsafe fn stream_term(
    s: &mut CStream,
    sw: &mut StreamWork<'_>,
    set: &mut DocSet,
    spare: &mut Spare,
    sink: &mut dyn SegmentSink,
    tbytes: &[u8],
    info: &SiftTermInfo,
) -> Result<bool, SiftError> {
    unsafe {
        let pc = seg_post_open(&mut *s.seg, info, Some(sw.tcxt), true);
        let mut live = *info;
        let haspos = (live.flags & SIFT_TERM_POS) != 0;
        let buffered = s.dirty && !haspos && live.df <= STREAM_POSTINGS;
        let mut pr = haspos.then(|| &mut *sift_post_pos_reader(core::ptr::from_mut(pc).cast(), sw.tcxt.as_ptr()));
        s.field = if sink.field_posting_dl() && sift_field_term(tbytes[0], s.nf.max(0) as usize) {
            c_int::from(tbytes[0] - SIFT_FIELD_BASE)
        } else {
            -1
        };
        if s.dirty && !buffered {
            live.df = stream_live_count(s, &mut *pc)? as u32;
        }
        if !buffered && live.df > 0 {
            sink.term(tbytes, &live)?;
        }
        if buffered || live.df > 0 {
            let cur = crate::posting_api::sift_post_cursor(pc);
            while let Some(&g) = cur_next(&mut *cur) {
                let docs = set.get(spare, &mut *s.seg, g.gid)?;
                stream_group_tf(sw, &mut *pc, &g)?;
                let mut rank = 0u32;
                for w_idx in 0..STREAM_SLICES {
                    rank += stream_slice_add(s, sw, &g, docs, w_idx, rank, 0, pr.as_deref_mut(), Some(sink))?;
                    if !buffered {
                        flush_postings(sw, &mut s.n, &mut s.poslen, haspos, sink)?;
                    }
                }
            }
        }
        if buffered && s.n > 0 {
            live.df = s.n;
            sink.term(tbytes, &live)?;
            flush_postings(sw, &mut s.n, &mut s.poslen, haspos, sink)?;
        }
        pg_mcxt_reset(Some(sw.tcxt));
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
pub(crate) unsafe fn open_pool(
    cx: &HostMemCtx,
    budget: usize,
    depth: c_int,
) -> Result<RefCell<Readers<'_>>, SiftError> {
    unsafe {
        let dcxt = mcxt_create(Some(cx), c"sift doc cache", true)?;
        let docs = DocSet::new(dcxt, budget, true)?;
        Ok(RefCell::new(Readers { cxt: cx, docs, free: None, made: 0, want: depth }))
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
        let _old_mcxt = crate::dispatch::switch_context(Some(cxt));
        let res = (|| -> Result<(), SiftError> {
            let mut s = <CStream as FromZeros>::new_zeroed();
            s.seg = seg;
            s.dirty = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
            let mut set = DocSet::new(&*cxt, budget, false)?;
            let mut spare = Spare::default();
            s.nf = sift_seg_index_nfields(&mut *seg);
            if s.nf > 0 && (*seg).fmt < SIFT_SEGFMT_FIELDDL {
                s.legacy = sift_seg_legacy_field_dl(&mut *seg, s.nf, Some(cxt));
            }
            let sw = work_new_rs(&*cxt)?;
            /* Stream live docs */
            let mut keys = [0u64; 1024];
            let mut dl = [0u16; 1024];
            let mut fdl_vec = if s.nf > 0 { vec![0u16; 1024 * (s.nf as usize)] } else { Vec::new() };
            let mut n = 0usize;
            let mut sb = (*seg).header().sb_lo;
            let sb_hi = (*seg).header().sb_hi;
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
                    let row = seg_page_rs(&mut *seg, &ch, p, Some(&mut live))?
                        .ok_or_else(|| sift_host::SiftError::invariant("missing document lengths for present page"))?
                        .as_ptr();
                    if ch.dirty {
                        seg_page_live_rs(&mut *seg, &ch, p, &mut live)?;
                    }
                    for (wd, &lw) in live.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                        let mut m = lw;
                        while m != 0 {
                            let o = wd * 64 + m.trailing_zeros() as usize;
                            keys[n] = (u64::from(ch.sb * (SIFT_SB_PAGES as u32) + (p as u32)) << 16) | ((o + 1) as u64);
                            if s.nf > 0 {
                                let nf = s.nf as usize;
                                sift_seg_doc_fields(
                                    &mut *seg,
                                    &ch,
                                    p as i32,
                                    o as i32,
                                    &s.legacy,
                                    &mut fdl_vec[n * nf..(n + 1) * nf],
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
            (*seg)
                .dict_mut()
                .scan(None, None, |term, info| stream_term(&mut s, sw, &mut set, &mut spare, sink, term, info))?;
            Ok(())
        })();
        drop(_old_mcxt);
        pg_mcxt_delete(Some(cxt));
        res
    }
}
