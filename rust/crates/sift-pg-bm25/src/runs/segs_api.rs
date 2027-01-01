use crate::fielddl_api::sift_seg_index_nfields;
use crate::host::{
    alloc_typed, host_in_temp_mcxt, host_mcxt_create_checked, pg_alloc_res, pg_mcxt_current, pg_mcxt_delete,
    pg_mem_sample, pg_pfree, raise_sift_err, spool_rewind, unwrap_or_raise,
};
use crate::livestream::{
    sift_seg_cursor_close, sift_seg_cursor_nfields, sift_seg_input_bytes, sift_seg_sb_bytes, sift_seg_term_bytes,
};
use crate::runs::cuts_shrink::put_encoded_to_io;
use crate::runs::entry::{
    merge_reader_bytes, merge_writer_bytes, run_new, run_open_write, runs_run_note_term, runs_segw_begin,
    sift_merge_term_bytes,
};
use crate::runs::io::io_varint_rs;
use crate::runs::{
    CMergeOut, CRunIO, CRunReader, CSiftRun, CSiftTermCut, IO_BUF, MAX_MERGE_FANIN, sift_rs_r3_dump_postings,
    sift_rs_r3_dump_term, sift_rs_r3_io_flush, sift_rs_r3_runs_merge_docs, sift_rs_r3_runs_merge_terms,
    sift_rs_r3_runs_reader_next_term,
};
use crate::seg_abi::{
    CSiftScoreRef, CSiftSegSink, CSiftSegment, SIFT_SB_PAGES, SIFT_SEC_POSTINGS, SIFT_SEG_POSITIONS, SIFT_TERM_POS,
    seg_maint_budget,
};
use crate::seg_api::{sift_segw_finish, sift_segw_finish_docs};
use crate::seg_live_api::{sift_seg_cursor, sift_seg_live_docs, sift_seg_readers, sift_seg_stream};
use crate::writer::{CSiftSegmentWriter, sift_segw_spool};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_bm25::runs::encode_dump_docs;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::shm::bm25_runs::{
    CSegReadPlan, RunSample, runs_choose_cuts, sift_rs_seg_read_plan_add, sift_rs_seg_read_plan_admit,
    sift_rs_seg_read_plan_docs, sift_rs_seg_read_plan_fits,
};
const TERM_COST: u64 = 32;
const SEG_SAMPLES: c_int = 256;
pub unsafe fn sift_seg_read_plan_add(plan: &mut CSegReadPlan, seg: *const SiftSegEntry) {
    unsafe {
        let seg = &*seg;
        sift_rs_seg_read_plan_add(plan, seg.sb_lo, seg.sb_hi, sift_seg_input_bytes());
    }
}
pub fn sift_seg_read_plan_fits(plan: &CSegReadPlan, budget: usize) -> bool {
    sift_rs_seg_read_plan_fits(plan, budget, sift_seg_term_bytes(), sift_seg_sb_bytes())
}
pub unsafe fn sift_seg_read_plan_admit(
    segs: *const SiftSegEntry,
    n: c_int,
    max_workers: c_int,
    budget_for: unsafe fn(c_int) -> usize,
    out_workers: &mut c_int,
    out_stream: &mut bool,
) -> c_int {
    if n <= 0 {
        *out_workers = 0;
        *out_stream = false;
        return 0;
    }
    let mut ranges = [(0, 0); MAX_MERGE_FANIN];
    let cnt = (n as usize).min(MAX_MERGE_FANIN);
    unsafe {
        for (range, seg) in ranges.iter_mut().zip(opt_slice(segs, cnt)) {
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
unsafe fn open_seg_readers(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    terms: bool,
    lo: *const CSiftTermCut,
    positions: &mut bool,
) -> *mut CRunReader {
    unsafe {
        let ns = nsegs.max(0) as usize;
        let segs_sl = opt_slice(segs, ns);
        let rd = unwrap_or_raise(alloc_typed::<CRunReader>(None, ns, true, false));
        let mut readers: *mut c_void = ptr::null_mut();
        if terms {
            let mut plan = CSegReadPlan::default();
            for &seg in segs_sl {
                sift_seg_read_plan_add(&mut plan, &raw const (&*seg).entry);
            }
            let docs_b = sift_rs_seg_read_plan_docs(
                &plan,
                merge_reader_bytes(budget),
                sift_seg_term_bytes(),
                sift_seg_sb_bytes(),
            );
            readers = sift_seg_readers(docs_b, plan.depth);
        }
        *positions = true;
        let lo_pair = if !lo.is_null() {
            let lo_ref = &*lo;
            (lo_ref.term.as_ptr().cast::<c_char>(), lo_ref.len)
        } else {
            (ptr::null(), 0)
        };
        for (i, (r, &seg)) in opt_slice_mut(rd, ns).iter_mut().zip(segs_sl.iter()).enumerate() {
            let seg_ref = &*seg;
            let hdr = &*seg_ref.hdr;
            r.idx = i as i32;
            r.klo = seg_ref.first_live.max((u64::from(hdr.sb_lo) * (SIFT_SB_PAGES as u64)) << 16);
            r.khi = (((u64::from(hdr.sb_hi) + 1) * (SIFT_SB_PAGES as u64)) << 16) - 1;
            r.sc = sift_seg_cursor(seg, readers.cast(), lo_pair.0, lo_pair.1).cast();
            r.nf = sift_seg_cursor_nfields(r.sc.cast());
            r.haspos = (seg_ref.entry.flags & SIFT_SEG_POSITIONS) != 0;
            *positions &= r.haspos;
            if terms {
                unwrap_or_raise(sift_rs_r3_runs_reader_next_term(r));
            }
        }
        rd
    }
}
pub unsafe fn sift_segs_cuts(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    min_bytes: u64,
    target: c_int,
    cuts: *mut CSiftTermCut,
) -> c_int {
    unsafe {
        host_in_temp_mcxt(c"sift segment cuts", false, |cxt| {
            if cuts.is_null() {
                return 0;
            }
            let mut samples: Vec<RunSample<'_>> = Vec::new();
            for &seg in opt_slice(segs, nsegs.max(0) as usize) {
                let seg = &*seg;
                let post = (&*seg.hdr).sections[SIFT_SEC_POSTINGS];
                let start = samples.len();
                let mut terms = 0;
                unwrap_or_raise(seg.dict_mut().samples(SEG_SAMPLES as usize, |term, off, n| {
                    if let Some(prev) = samples[start..].last_mut() {
                        prev.vol = off - prev.off + terms * TERM_COST;
                    }
                    let copy = pg_alloc_res::<u8>(Some(cxt), term.len().max(1), false, false)?;
                    sift_pg_base::guard::write_slice(copy, term);
                    samples.push(RunSample { off, vol: 0, term: opt_slice(copy, term.len()) });
                    terms = n;
                    Ok(())
                }));
                if let Some(last) = samples[start..].last_mut() {
                    last.vol = (post.off + post.len).max(last.off) - last.off + terms * TERM_COST;
                }
            }
            let selected = runs_choose_cuts(&mut samples, min_bytes, target);
            let ncuts = selected.len() as i32;
            sift_pg_base::guard::write_slice(cuts.cast(), &selected);
            pg_mem_sample();
            ncuts
        })
    }
}
pub unsafe fn sift_segs_write_docs(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: Option<&sift_abi::HostMemCtx>,
) -> *mut CSiftSegmentWriter {
    unsafe {
        let res = host_in_temp_mcxt(c"sift segment docs", false, |_cxt| {
            let mut positions = false;
            let rd = open_seg_readers(segs, nsegs, budget, false, ptr::null(), &mut positions);
            let sw = runs_segw_begin(wt, seg_gen, ref_p, mcxt, positions, (&*rd).nf, 0, budget, ptr::null_mut());
            let mut mo = CMergeOut { sw: sw.cast(), ..CMergeOut::default() };
            let r = sift_rs_r3_runs_merge_docs(&mut mo, rd, nsegs);
            pg_mem_sample();
            for rr in opt_slice(rd, nsegs.max(0) as usize) {
                sift_seg_cursor_close(rr.sc.cast());
            }
            r.map(|()| sw)
        });
        let sw = unwrap_or_raise(res);
        sift_segw_finish_docs(sw);
        sw
    }
}
pub unsafe fn sift_segs_write_range(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    lo: *const CSiftTermCut,
    hi: *const CSiftTermCut,
    rw: *mut CSiftSegmentWriter,
) {
    unsafe {
        let res = host_in_temp_mcxt(c"sift segment range", true, |_cxt| {
            let mut positions = false;
            let rd = open_seg_readers(segs, nsegs, budget, true, lo, &mut positions);
            let mut mo = CMergeOut { sw: rw.cast(), budget, ..CMergeOut::default() };
            let r = sift_rs_r3_runs_merge_terms(rd, nsegs, positions, &mut mo, hi);
            pg_mem_sample();
            for rr in opt_slice(rd, nsegs.max(0) as usize) {
                sift_seg_cursor_close(rr.sc.cast());
            }
            r
        });
        unwrap_or_raise(res);
    }
}
pub unsafe fn sift_segs_write(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    unsafe {
        let cxt = host_mcxt_create_checked(pg_mcxt_current().as_ref(), c"sift segment write", true);
        let sw = sift_segs_write_docs(segs, nsegs, budget, wt, seg_gen, ref_p, cxt.as_ref());
        sift_segw_spool(&mut *sw, sift_merge_term_bytes(merge_writer_bytes(budget)));
        sift_segs_write_range(segs, nsegs, budget, ptr::null(), ptr::null(), sw);
        sift_segw_finish(sw, entry);
        pg_mcxt_delete(cxt);
    }
}
struct DumpState {
    io: CRunIO,
    prev: u64,
    ndocs: u64,
    nf: c_int,
    run: *mut CSiftRun,
}
unsafe extern "C" fn dump_docs_cb(arg: *mut c_void, keys: *const u64, dl: *const u16, fdl: *const u16, n: c_int) {
    unsafe {
        let ds = &mut *arg.cast::<DumpState>();
        let (count, fields) = (n.max(0) as usize, ds.nf.max(0) as usize);
        let (keys, lengths) = (opt_slice(keys, count), opt_slice(dl, count));
        let mut buf = Vec::with_capacity(count * (12 + fields * 3));
        encode_dump_docs(&mut ds.prev, keys, lengths, opt_slice(fdl, count * fields), fields, &mut buf);
        unwrap_or_raise(put_encoded_to_io(&raw mut ds.io, &buf));
        ds.ndocs -= n as u64;
    }
}
unsafe extern "C" fn dump_term_cb(arg: *mut c_void, term: *const u8, len: c_int, info: *const SiftTermInfo) {
    unsafe {
        let ds = &mut *arg.cast::<DumpState>();
        let info = &*info;
        let haspos = (info.flags & SIFT_TERM_POS) != 0;
        unwrap_or_raise(sift_rs_r3_dump_term(
            &raw mut ds.io,
            opt_slice(term, len.max(0) as usize),
            u64::from(info.df),
            haspos,
        ));
        ds.prev = 0;
        runs_run_note_term(ds.run, len, u64::from(info.df), if haspos { info.pos_len } else { 0 });
    }
}
unsafe extern "C" fn dump_postings_cb(
    arg: *mut c_void,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    pos: *const u8,
    poslen: *const u32,
    n: c_int,
) {
    unsafe {
        let ds = &mut *arg.cast::<DumpState>();
        unwrap_or_raise(sift_rs_r3_dump_postings(
            &raw mut ds.io,
            &raw mut ds.prev,
            opt_slice(keys, n.max(0) as usize),
            opt_slice(tf, n.max(0) as usize),
            opt_slice(dl, n.max(0) as usize),
            pos,
            poslen,
            n,
        ));
    }
}
pub unsafe fn sift_run_from_segment(
    seg: *mut CSiftSegment,
    _ref_p: *const CSiftScoreRef,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftRun {
    unsafe {
        let ndocs = sift_seg_live_docs(seg);
        if ndocs == 0 {
            return ptr::null_mut();
        }
        let nf = sift_seg_index_nfields(seg);
        let budget = seg_maint_budget();
        let mut _mcxt = Some(crate::dispatch::PgMcxtGuard::switch(mcxt));
        let run_ptr = run_new(mcxt.as_ref(), ptr::null_mut(), ptr::null_mut(), 0, 0, nf);
        let mut ds = DumpState { io: FromZeros::new_zeroed(), prev: 0, ndocs, nf, run: run_ptr };
        ds.io.spool = run_open_write(run_ptr);
        ds.io.cap = IO_BUF.min(BLCKSZ.max(budget / 16)) as i32;
        let buf_raw = unwrap_or_raise(pg_alloc_res::<u8>(mcxt.as_ref(), ds.io.cap as usize, false, false));
        ds.io.buf = buf_raw;
        (&mut *run_ptr).ndocs = ndocs;
        let seg_flags = (&*seg).entry.flags;
        let seg_gen = (&*seg).entry.seg_gen;
        unwrap_or_raise((|| -> Result<(), SiftError> {
            io_varint_rs(&mut ds.io, ndocs)?;
            io_varint_rs(&mut ds.io, u64::from((seg_flags & SIFT_SEG_POSITIONS) != 0))?;
            io_varint_rs(&mut ds.io, nf as u64)?;
            io_varint_rs(&mut ds.io, 0)
        })());
        let sink = CSiftSegSink {
            docs: Some(dump_docs_cb),
            term: Some(dump_term_cb),
            postings: Some(dump_postings_cb),
            field_posting_dl: true,
        };
        sift_seg_stream(seg, budget / 2, &sink, (&raw mut ds).cast());
        if ds.ndocs != 0 {
            let err = SiftError::invariant(format!(
                "sift: segment {seg_gen} lists {ndocs} live docs but streamed another number"
            ));
            _mcxt = None;
            raise_sift_err(err);
        }
        let spool = (&*run_ptr).spool;
        unwrap_or_raise((|| -> Result<(), SiftError> {
            io_varint_rs(&mut ds.io, 0)?;
            sift_rs_r3_io_flush(&raw mut ds.io)?;
            spool_rewind(spool)
        })());
        pg_pfree(buf_raw);
        drop(_mcxt);
        run_ptr
    }
}
