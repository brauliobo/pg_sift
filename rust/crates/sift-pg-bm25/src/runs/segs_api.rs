use crate::fielddl_api::sift_seg_index_nfields;
use crate::host::{
    alloc_typed, host_in_temp_mcxt, host_mcxt_create_checked, pg_alloc_res, pg_mcxt_current, pg_mcxt_delete,
    pg_mem_sample, pg_pfree, raise_sift_err, unwrap_or_raise,
};
use crate::liveness::live_docs;
use crate::livestream::{
    sift_seg_cursor_close, sift_seg_cursor_nfields, sift_seg_input_bytes, sift_seg_sb_bytes, sift_seg_term_bytes,
};
use crate::runs::entry::{
    merge_reader_bytes, merge_writer_bytes, run_new, run_open_write, runs_run_note_term, runs_segw_begin,
    sift_merge_term_bytes,
};
use crate::runs::io::io_varint_rs;
use crate::runs::{
    CRunIO, CRunReader, CSiftRun, CSiftTermCut, IO_BUF, MAX_MERGE_FANIN, MergeOutput, sift_rs_r3_runs_merge_terms,
};
use crate::seg_abi::{
    CSiftScoreRef, CSiftSegment, SIFT_SB_PAGES, SIFT_SEC_POSTINGS, SIFT_SEG_POSITIONS, SIFT_TERM_POS, seg_maint_budget,
};
use crate::seg_api::{sift_segw_finish, sift_segw_finish_docs};
use crate::writer::{CSiftSegmentWriter, sift_segw_spool};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::c_int;

use sift_abi::pg::BLCKSZ;
use sift_bm25::runs::{encode_dump_docs, encode_dump_postings, encode_dump_term};
use sift_bm25::segment::batch::{DocBatch, PostingBatch};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::shm::bm25_runs::{
    CSegReadPlan, sift_rs_seg_read_plan_add, sift_rs_seg_read_plan_admit, sift_rs_seg_read_plan_docs,
    sift_rs_seg_read_plan_fits,
};
const TERM_COST: u64 = 32;
const SEG_SAMPLES: c_int = 256;
pub fn sift_seg_read_plan_add(plan: &mut CSegReadPlan, seg: &SiftSegEntry) {
    sift_rs_seg_read_plan_add(plan, seg.sb_lo, seg.sb_hi, sift_seg_input_bytes());
}
pub fn sift_seg_read_plan_fits(plan: &CSegReadPlan, budget: usize) -> bool {
    sift_rs_seg_read_plan_fits(plan, budget, sift_seg_term_bytes(), sift_seg_sb_bytes())
}
pub unsafe fn sift_seg_read_plan_admit(
    segs: &[SiftSegEntry],
    max_workers: c_int,
    budget_for: unsafe fn(c_int) -> usize,
    out_workers: &mut c_int,
    out_stream: &mut bool,
) -> c_int {
    if segs.is_empty() {
        *out_workers = 0;
        *out_stream = false;
        return 0;
    }
    let mut ranges = [(0, 0); MAX_MERGE_FANIN];
    let cnt = segs.len().min(MAX_MERGE_FANIN);
    unsafe {
        for (range, seg) in ranges.iter_mut().zip(segs) {
            *range = (seg.sb_lo, seg.sb_hi);
        }
        let (count, workers, stream) = sift_rs_seg_read_plan_admit(
            &ranges[..cnt],
            max_workers,
            sift_seg_input_bytes(),
            sift_seg_term_bytes(),
            sift_seg_sb_bytes(),
            |n| budget_for(n),
        );
        *out_workers = workers;
        *out_stream = stream;
        count
    }
}
unsafe fn with_readers<T>(
    segs: &mut [&mut CSiftSegment],
    budget: usize,
    terms: bool,
    lo: Option<&CSiftTermCut>,
    merge: impl FnOnce(&mut [CRunReader<'_>], bool) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let ns = segs.len();
        let rd = opt_slice_mut(
            alloc_typed::<CRunReader<'_>>(None, ns, true, false)?.as_mut_ptr().cast::<CRunReader<'_>>(),
            ns,
        );
        let mut readers = None;
        if terms {
            let mut plan = CSegReadPlan::default();
            for seg in segs.iter() {
                sift_seg_read_plan_add(&mut plan, &seg.entry);
            }
            let docs_b = sift_rs_seg_read_plan_docs(
                &plan,
                merge_reader_bytes(budget),
                sift_seg_term_bytes(),
                sift_seg_sb_bytes(),
            );
            readers = Some(crate::livestream::open_pool(&*pg_mcxt_current(), docs_b, plan.depth)?);
        }
        let mut positions = true;
        let lower = lo.map(CSiftTermCut::bytes);
        for (i, (r, seg_ref)) in rd.iter_mut().zip(segs.iter_mut()).enumerate() {
            let hdr = seg_ref.header();
            r.idx = i as i32;
            r.klo = seg_ref.first_live.max((u64::from(hdr.sb_lo) * (SIFT_SB_PAGES as u64)) << 16);
            r.khi = (((u64::from(hdr.sb_hi) + 1) * (SIFT_SB_PAGES as u64)) << 16) - 1;
            r.haspos = (seg_ref.entry.flags & SIFT_SEG_POSITIONS) != 0;
            let cursor = crate::livestream::open_cursor(seg_ref, readers.as_ref(), lower)?;
            r.nf = sift_seg_cursor_nfields(cursor);
            r.sc = Some(cursor);
            positions &= r.haspos;
            if terms {
                super::reader::reader_next_term_rs(r)?;
            }
        }
        let result = merge(rd, positions);
        pg_mem_sample();
        for r in rd {
            if let Some(cursor) = r.sc.take() {
                sift_seg_cursor_close(cursor);
            }
        }
        result
    }
}
pub unsafe fn sift_segs_cuts(
    segs: &mut [&mut CSiftSegment],
    min_bytes: u64,
    target: usize,
) -> Result<Vec<CSiftTermCut>, SiftError> {
    use sift_bm25::seg_read_plan::{SegmentSample, choose_cuts};
    unsafe {
        host_in_temp_mcxt(c"sift segment cuts", false, |_| {
            let mut samples: Vec<SegmentSample> = Vec::new();
            for seg_ref in segs {
                let post = seg_ref.header().sections[SIFT_SEC_POSTINGS];
                let first = samples.len();
                let mut previous = 0;
                seg_ref.dict_mut().samples(SEG_SAMPLES as usize, |term, off, nterms| {
                    if let Some(last) = samples[first..].last_mut() {
                        last.volume += off - previous;
                    }
                    samples.push(SegmentSample { term: term.into(), volume: nterms * TERM_COST });
                    previous = off;
                    Ok(())
                })?;
                if let Some(last) = samples[first..].last_mut() {
                    last.volume += (post.off + post.len).saturating_sub(previous);
                }
            }
            let cuts = choose_cuts(&mut samples, min_bytes, target);
            pg_mem_sample();
            Ok(cuts)
        })
    }
}
pub unsafe fn sift_segs_write_docs<'cx>(
    segs: &mut [&mut CSiftSegment],
    budget: usize,
    wt: &sift_abi::HostWriteTarget,
    seg_gen: u64,
    score: &CSiftScoreRef,
    mcxt: &'cx sift_abi::HostMemCtx,
) -> Result<&'cx mut CSiftSegmentWriter<'cx>, SiftError> {
    unsafe {
        let sw = host_in_temp_mcxt(c"sift segment docs", false, |_| {
            with_readers(segs, budget, false, None, |rd, positions| {
                let sw = runs_segw_begin(
                    wt,
                    seg_gen,
                    score,
                    mcxt,
                    positions,
                    rd[0].nf,
                    0,
                    budget,
                    super::RunFiles::default(),
                )?;
                super::merge_docs::runs_merge_docs_rs(&mut MergeOutput::Segment(sw), rd)?;
                Ok(sw)
            })
        })?;
        sift_segw_finish_docs(sw);
        Ok(sw)
    }
}
pub unsafe fn sift_segs_write_range(
    segs: &mut [&mut CSiftSegment],
    budget: usize,
    lo: Option<&CSiftTermCut>,
    hi: Option<&CSiftTermCut>,
    writer: &mut CSiftSegmentWriter<'_>,
) -> Result<(), SiftError> {
    unsafe {
        host_in_temp_mcxt(c"sift segment range", true, |_| {
            with_readers(segs, budget, true, lo, |rd, positions| {
                sift_rs_r3_runs_merge_terms(rd, positions, &mut MergeOutput::Segment(writer), hi, budget)
            })
        })
    }
}
pub unsafe fn sift_segs_write(
    segs: &mut [&mut CSiftSegment],
    budget: usize,
    wt: &sift_abi::HostWriteTarget,
    seg_gen: u64,
    score: &CSiftScoreRef,
    entry: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        let cxt = host_mcxt_create_checked(pg_mcxt_current().as_ref(), c"sift segment write", true);
        let result = (|| {
            let sw = sift_segs_write_docs(segs, budget, wt, seg_gen, score, cxt)?;
            sift_segw_spool(sw, sift_merge_term_bytes(merge_writer_bytes(budget)));
            sift_segs_write_range(segs, budget, None, None, sw)?;
            sift_segw_finish(sw, entry);
            Ok(())
        })();
        pg_mcxt_delete(Some(cxt));
        result
    }
}
struct DumpState<'a> {
    io: CRunIO,
    prev: u64,
    ndocs: u64,
    nf: c_int,
    run: &'a mut CSiftRun,
}
impl DumpState<'_> {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        super::io_put_rs(&mut self.io, bytes)
    }
}
impl crate::livestream::SegmentSink for DumpState<'_> {
    fn field_posting_dl(&self) -> bool {
        true
    }
    fn docs(&mut self, docs: DocBatch<'_>) -> Result<(), SiftError> {
        let fields = self.nf.max(0) as usize;
        let mut buf = Vec::with_capacity(docs.keys.len() * (12 + fields * 3));
        encode_dump_docs(&mut self.prev, docs.keys, docs.lengths, docs.field_lengths, fields, &mut buf);
        self.append(&buf)?;
        self.ndocs -= docs.keys.len() as u64;
        Ok(())
    }
    fn term(&mut self, term: &[u8], info: &SiftTermInfo) -> Result<(), SiftError> {
        let haspos = info.flags & SIFT_TERM_POS != 0;
        let df = u64::from(info.df);
        let mut buf = Vec::with_capacity(term.len() + 24);
        encode_dump_term(term, df, haspos, &mut buf);
        self.append(&buf)?;
        self.prev = 0;
        runs_run_note_term(self.run, term.len() as i32, df, if haspos { info.pos_len } else { 0 });
        Ok(())
    }
    fn postings(&mut self, batch: PostingBatch<'_>) -> Result<(), SiftError> {
        let (pos, lengths) = batch.positions.map(|p| (p.records, p.lengths)).unzip();
        let mut buf = Vec::with_capacity(batch.keys.len() * 16 + pos.map_or(0, <[u8]>::len));
        encode_dump_postings(
            &mut self.prev,
            batch.keys,
            batch.tf,
            batch.lengths,
            pos,
            lengths.unwrap_or_default(),
            &mut buf,
        );
        self.append(&buf)
    }
}
pub unsafe fn sift_run_from_segment<'cx>(
    seg: &mut CSiftSegment,
    mcxt: &'cx sift_abi::HostMemCtx,
) -> Option<&'cx mut CSiftRun> {
    unsafe {
        let ndocs = unwrap_or_raise(live_docs(seg));
        if ndocs == 0 {
            return None;
        }
        let nf = sift_seg_index_nfields(seg);
        let budget = seg_maint_budget();
        let mut _mcxt = Some(crate::dispatch::switch_context(Some(mcxt)));
        let run_ptr = run_new(Some(mcxt), crate::runs::RunFiles::default(), 0, 0, nf);
        let mut ds = DumpState { io: FromZeros::new_zeroed(), prev: 0, ndocs, nf, run: &mut *run_ptr };
        ds.io.spool = Some(unwrap_or_raise(run_open_write(ds.run)));
        ds.io.cap = IO_BUF.min(BLCKSZ.max(budget / 16)) as i32;
        let buf_raw =
            unwrap_or_raise(pg_alloc_res(Some(mcxt), ds.io.cap as usize, true, false)).as_mut_ptr().cast::<u8>();
        ds.io.buf = buf_raw;
        ds.run.ndocs = ndocs;
        let seg_flags = (&*seg).entry.flags;
        let seg_gen = (&*seg).entry.seg_gen;
        unwrap_or_raise((|| -> Result<(), SiftError> {
            io_varint_rs(&mut ds.io, ndocs)?;
            io_varint_rs(&mut ds.io, u64::from((seg_flags & SIFT_SEG_POSITIONS) != 0))?;
            io_varint_rs(&mut ds.io, nf as u64)?;
            io_varint_rs(&mut ds.io, 0)
        })());
        unwrap_or_raise(crate::livestream::stream_segment(&mut *seg, budget / 2, &mut ds));
        if ds.ndocs != 0 {
            let err = SiftError::invariant(format!(
                "sift: segment {seg_gen} lists {ndocs} live docs but streamed another number"
            ));
            _mcxt = None;
            raise_sift_err(err);
        }
        unwrap_or_raise((|| -> Result<(), SiftError> {
            io_varint_rs(&mut ds.io, 0)?;
            super::io::io_flush_rs(&mut ds.io)?;
            ds.io.storage()?.rewind()
        })());
        ds.run.spool = ds.io.spool.take();
        pg_pfree(buf_raw);
        drop(_mcxt);
        Some(ds.run)
    }
}
