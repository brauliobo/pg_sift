//! Direct C-ABI entrypoints for BM25 segment read plans, cuts, segment-direct merges,
//! and segment-to-run streaming (split from `runs_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::{check_r3, copy_c_field};
use crate::flip1_bm25::dict_api::CSiftDict;
use crate::flip1_bm25::dict_read_api::sift_dict_samples;
use crate::flip1_bm25::fielddl_api::sift_seg_index_nfields;
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::r3_bm25_ffi::host::{
    host_in_temp_mcxt, host_mcxt_create_checked, r3_host_alloc, r3_host_mcxt_current,
    r3_host_mcxt_delete, r3_host_mcxt_switch, r3_host_mem_sample, r3_host_pfree, r3_host_repalloc,
    r3_host_spool_rewind,
};
use crate::r3_bm25_ffi::livestream::{
    sift_seg_cursor_close, sift_seg_cursor_nfields, sift_seg_input_bytes, sift_seg_sb_bytes,
    sift_seg_term_bytes,
};
use crate::r3_bm25_ffi::runs::io::io_varint_rs;
use crate::r3_bm25_ffi::runs::runs_api::{
    merge_reader_bytes, merge_writer_bytes, run_new, run_open_write, runs_run_note_term,
    runs_segw_begin, sift_merge_term_bytes,
};
use crate::r3_bm25_ffi::runs::{
    CMergeOut, CRunIO, CRunReader, CSiftRun, CSiftTermCut, IO_BUF, MAX_MERGE_FANIN,
    sift_rs_r3_dump_docs, sift_rs_r3_dump_postings, sift_rs_r3_dump_term, sift_rs_r3_io_flush,
    sift_rs_r3_runs_merge_docs, sift_rs_r3_runs_merge_terms, sift_rs_r3_runs_reader_next_term,
};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftScoreRef, CSiftSegSink, CSiftSegment, SIFT_SB_PAGES, SIFT_SEC_POSTINGS,
    SIFT_SEG_POSITIONS, SIFT_TERM_POS, r3_seg_maint_budget,
};
use crate::r3_bm25_ffi::seg_api::{sift_segw_finish, sift_segw_finish_docs};
use crate::r3_bm25_ffi::seg_live_api::{
    sift_seg_cursor, sift_seg_live_docs, sift_seg_readers, sift_seg_stream,
};
use crate::r3_bm25_ffi::writer::{CSiftSegmentWriter, sift_segw_spool};
use crate::tbc_rest_ffi::bm25_runs::{
    CRunSample, CSegReadPlan, runs_choose_cuts, sift_rs_seg_read_plan_add,
    sift_rs_seg_read_plan_admit, sift_rs_seg_read_plan_docs, sift_rs_seg_read_plan_fits,
};

const TERM_COST: u64 = 32;
const SEG_SAMPLES: c_int = 256;

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_read_plan_add(plan: *mut CSegReadPlan, seg: *const SiftSegEntry) {
    // SAFETY: delegates to Rust read plan helper.
    unsafe { sift_rs_seg_read_plan_add(plan, (*seg).sb_lo, (*seg).sb_hi, sift_seg_input_bytes()) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_read_plan_fits(plan: *const CSegReadPlan, budget: usize) -> bool {
    // SAFETY: delegates to Rust read plan helper.
    unsafe { sift_rs_seg_read_plan_fits(plan, budget, sift_seg_term_bytes(), sift_seg_sb_bytes()) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_read_plan_admit(
    segs: *const SiftSegEntry,
    n: c_int,
    max_workers: c_int,
    budget_for: unsafe extern "C" fn(c_int) -> usize,
    out_workers: *mut c_int,
    out_stream: *mut bool,
) -> c_int {
    if n <= 0 {
        // SAFETY: valid output pointers.
        unsafe {
            *out_workers = 0;
            *out_stream = false;
        }
        return 0;
    }
    let mut los = [0u32; MAX_MERGE_FANIN];
    let mut his = [0u32; MAX_MERGE_FANIN];
    let cnt = (n as usize).min(MAX_MERGE_FANIN);
    // SAFETY: copies SB bounds and delegates to Rust admission helper.
    unsafe {
        for i in 0..cnt {
            los[i] = (*segs.add(i)).sb_lo;
            his[i] = (*segs.add(i)).sb_hi;
        }
        sift_rs_seg_read_plan_admit(
            los.as_ptr(),
            his.as_ptr(),
            cnt as c_int,
            max_workers,
            sift_seg_input_bytes(),
            sift_seg_term_bytes(),
            sift_seg_sb_bytes(),
            budget_for,
            out_workers,
            out_stream,
        )
    }
}

unsafe fn open_seg_readers(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    terms: bool,
    lo: *const CSiftTermCut,
    positions: *mut bool,
    eb: *mut SiftErrBuf,
) -> *mut CRunReader {
    // SAFETY: opens `CRunReader` array over segment cursors.
    unsafe {
        let mut rd_raw: *mut c_void = ptr::null_mut();
        check_r3(
            r3_host_alloc(
                r3_host_mcxt_current(),
                (nsegs as usize) * size_of::<CRunReader>(),
                true,
                false,
                &mut rd_raw,
                eb,
            ),
            &*eb,
        );
        let rd = rd_raw.cast::<CRunReader>();
        let mut readers: *mut c_void = ptr::null_mut();
        if terms {
            let mut plan = MaybeUninit::<CSegReadPlan>::zeroed().assume_init();
            for i in 0..(nsegs as usize) {
                sift_seg_read_plan_add(&mut plan, &raw const (**segs.add(i)).entry);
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
        for i in 0..(nsegs as usize) {
            let seg = *segs.add(i);
            let r = &mut *rd.add(i);
            r.idx = i as c_int;
            r.klo = (*seg)
                .first_live
                .max((u64::from((*(*seg).hdr).sb_lo) * (SIFT_SB_PAGES as u64)) << 16);
            r.khi = (((u64::from((*(*seg).hdr).sb_hi) + 1) * (SIFT_SB_PAGES as u64)) << 16) - 1;
            let (lt, ll) = if !lo.is_null() {
                ((*lo).term.as_ptr().cast::<c_char>(), (*lo).len)
            } else {
                (ptr::null(), 0)
            };
            r.sc = sift_seg_cursor(seg, readers, lt, ll);
            r.nf = sift_seg_cursor_nfields(r.sc.cast());
            r.haspos = ((*seg).entry.flags & SIFT_SEG_POSITIONS) != 0;
            *positions &= r.haspos;
            if terms {
                check_r3(sift_rs_r3_runs_reader_next_term(r, eb), &*eb);
            }
        }
        rd
    }
}

struct SegSamples {
    all: *mut CRunSample,
    n: c_int,
    cap: c_int,
    terms: u64,
}

unsafe extern "C" fn seg_sample_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    post_off: u64,
    nterms: u64,
) {
    let ss = arg.cast::<SegSamples>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: appends sample to `ss->all`.
    unsafe {
        let mut copy_raw: *mut c_void = ptr::null_mut();
        check_r3(
            r3_host_alloc(
                r3_host_mcxt_current(),
                len.max(1) as usize,
                false,
                false,
                &mut copy_raw,
                &mut eb,
            ),
            &eb,
        );
        if (*ss).n > 0 {
            let prev = &mut *(*ss).all.add(((*ss).n - 1) as usize);
            prev.vol = post_off - prev.off + (*ss).terms * TERM_COST;
        }
        if (*ss).n == (*ss).cap {
            let nc = 16.max((*ss).cap * 2);
            let bytes = (nc as usize) * size_of::<CRunSample>();
            let mut nb: *mut c_void = ptr::null_mut();
            let st = if (*ss).all.is_null() {
                r3_host_alloc(
                    r3_host_mcxt_current(),
                    bytes,
                    false,
                    false,
                    &mut nb,
                    &mut eb,
                )
            } else {
                r3_host_repalloc((*ss).all.cast(), bytes, false, &mut nb, &mut eb)
            };
            check_r3(st, &eb);
            (*ss).all = nb.cast::<CRunSample>();
            (*ss).cap = nc;
        }
        if len > 0 {
            ptr::copy_nonoverlapping(term.cast::<u8>(), copy_raw.cast::<u8>(), len as usize);
        }
        *(*ss).all.add((*ss).n as usize) = CRunSample {
            off: post_off,
            vol: 0,
            len,
            term: copy_raw.cast::<u8>(),
        };
        (*ss).n += 1;
        (*ss).terms = nterms;
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segs_cuts(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    min_bytes: u64,
    target: c_int,
    cuts: *mut CSiftTermCut,
) -> c_int {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: samples dictionary terms from every segment inside a temporary context.
    unsafe {
        host_in_temp_mcxt(c"sift segment cuts", false, |cxt, _e| {
            let mut all: *mut CRunSample = ptr::null_mut();
            let mut nall: c_int = 0;
            let mut cap: c_int = 0;
            for i in 0..(nsegs as usize) {
                let seg = *segs.add(i);
                let post = (*(*seg).hdr).sections[SIFT_SEC_POSTINGS];
                let first = nall;
                let mut ss = SegSamples {
                    all: ptr::null_mut(),
                    n: 0,
                    cap: 0,
                    terms: 0,
                };
                sift_dict_samples(
                    (*seg).dict.cast::<CSiftDict>(),
                    SEG_SAMPLES,
                    Some(seg_sample_cb),
                    (&raw mut ss).cast(),
                );
                if ss.n > 0 {
                    let last = &mut *ss.all.add((ss.n - 1) as usize);
                    last.vol =
                        (post.off + post.len).max(last.off) - last.off + ss.terms * TERM_COST;
                }
                if nall + ss.n > cap {
                    cap = 64.max((2 * cap).max(nall + ss.n));
                    let bytes = (cap as usize) * size_of::<CRunSample>();
                    let mut nb: *mut c_void = ptr::null_mut();
                    let st = if all.is_null() {
                        r3_host_alloc(cxt, bytes, false, false, &mut nb, &mut eb)
                    } else {
                        r3_host_repalloc(all.cast(), bytes, false, &mut nb, &mut eb)
                    };
                    check_r3(st, &eb);
                    all = nb.cast::<CRunSample>();
                }
                if ss.n > 0 {
                    ptr::copy_nonoverlapping(ss.all, all.add(first as usize), ss.n as usize);
                }
                nall += ss.n;
            }
            let ncuts = runs_choose_cuts(all.cast(), nall, min_bytes, target, cuts.cast());
            r3_host_mem_sample();
            ncuts
        })
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segs_write_docs(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
) -> *mut CSiftSegmentWriter {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: merges doc headers from segments inside a temporary context.
    let (st, sw) = unsafe {
        host_in_temp_mcxt(c"sift segment docs", false, |_cxt, _e| {
            let mut positions = false;
            let rd = open_seg_readers(
                segs,
                nsegs,
                budget,
                false,
                ptr::null(),
                &mut positions,
                &mut eb,
            );
            let mut mo = MaybeUninit::<CMergeOut>::zeroed().assume_init();
            let sw = runs_segw_begin(
                wt,
                seg_gen,
                ref_p,
                mcxt,
                positions,
                (*rd).nf,
                0,
                budget,
                ptr::null_mut(),
            );
            mo.sw = sw.cast();
            let st = sift_rs_r3_runs_merge_docs(&mut mo, rd, nsegs, &mut eb);
            r3_host_mem_sample();
            for i in 0..(nsegs as usize) {
                sift_seg_cursor_close((*rd.add(i)).sc.cast());
            }
            (st, sw)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe {
        check_r3(st, &eb);
        sift_segw_finish_docs(sw);
    }
    sw
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segs_write_range(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    lo: *const CSiftTermCut,
    hi: *const CSiftTermCut,
    rw: *mut CSiftSegmentWriter,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: merges segment terms in `[lo, hi)` inside a temporary context.
    let st = unsafe {
        host_in_temp_mcxt(c"sift segment range", true, |_cxt, _e| {
            let mut positions = false;
            let rd = open_seg_readers(segs, nsegs, budget, true, lo, &mut positions, &mut eb);
            let mut mo = MaybeUninit::<CMergeOut>::zeroed().assume_init();
            mo.sw = rw.cast();
            mo.budget = budget;
            let st = sift_rs_r3_runs_merge_terms(rd, nsegs, positions, &mut mo, hi, &mut eb);
            r3_host_mem_sample();
            for i in 0..(nsegs as usize) {
                sift_seg_cursor_close((*rd.add(i)).sc.cast());
            }
            st
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segs_write(
    segs: *mut *mut CSiftSegment,
    nsegs: c_int,
    budget: usize,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    // SAFETY: writes merged segment from `segs[..nsegs]`.
    unsafe {
        let cxt = host_mcxt_create_checked(r3_host_mcxt_current(), c"sift segment write", true);
        let sw = sift_segs_write_docs(segs, nsegs, budget, wt, seg_gen, ref_p, cxt);
        sift_segw_spool(sw, sift_merge_term_bytes(merge_writer_bytes(budget)));
        sift_segs_write_range(segs, nsegs, budget, ptr::null(), ptr::null(), sw);
        sift_segw_finish(sw, entry);
        r3_host_mcxt_delete(cxt);
    }
}

struct DumpState {
    io: CRunIO,
    prev: u64,
    ndocs: u64,
    nf: c_int,
    run: *mut CSiftRun,
}

unsafe extern "C" fn dump_docs_cb(
    arg: *mut c_void,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    n: c_int,
) {
    let ds = arg.cast::<DumpState>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: dumps docs batch into run IO.
    let st = unsafe {
        sift_rs_r3_dump_docs(
            &raw mut (*ds).io,
            &raw mut (*ds).prev,
            keys,
            dl,
            fdl,
            (*ds).nf,
            n,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe {
        check_r3(st, &eb);
        (*ds).ndocs -= n as u64;
    }
}

unsafe extern "C" fn dump_term_cb(
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
) {
    let ds = arg.cast::<DumpState>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: dumps term header into run IO.
    unsafe {
        let haspos = ((*info).flags & SIFT_TERM_POS) != 0;
        let st = sift_rs_r3_dump_term(
            &raw mut (*ds).io,
            term,
            len,
            u64::from((*info).df),
            haspos,
            &mut eb,
        );
        check_r3(st, &eb);
        (*ds).prev = 0;
        runs_run_note_term(
            (*ds).run,
            len,
            u64::from((*info).df),
            if haspos { (*info).pos_len } else { 0 },
        );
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
    let ds = arg.cast::<DumpState>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: dumps postings batch into run IO.
    let st = unsafe {
        sift_rs_r3_dump_postings(
            &raw mut (*ds).io,
            &raw mut (*ds).prev,
            keys,
            tf,
            dl,
            pos,
            poslen,
            n,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_run_from_segment(
    seg: *mut CSiftSegment,
    _ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
) -> *mut CSiftRun {
    // SAFETY: streams live part of `seg` into a new `CSiftRun` allocated in `mcxt`.
    unsafe {
        let ndocs = sift_seg_live_docs(seg);
        if ndocs == 0 {
            return ptr::null_mut();
        }
        let nf = sift_seg_index_nfields(seg);
        let budget = r3_seg_maint_budget();
        let old = r3_host_mcxt_switch(mcxt);
        let run = run_new(mcxt, ptr::null_mut(), ptr::null_mut(), 0, 0, nf);
        let mut eb = SiftErrBuf::zeroed();
        let mut ds = DumpState {
            io: MaybeUninit::zeroed().assume_init(),
            prev: 0,
            ndocs,
            nf,
            run,
        };
        ds.io.spool = run_open_write(run);
        ds.io.cap = IO_BUF.min(BLCKSZ.max(budget / 16)) as c_int;
        let mut buf_raw: *mut c_void = ptr::null_mut();
        check_r3(
            r3_host_alloc(
                mcxt,
                ds.io.cap as usize,
                false,
                false,
                &mut buf_raw,
                &mut eb,
            ),
            &eb,
        );
        ds.io.buf = buf_raw.cast::<u8>();
        (*run).ndocs = ndocs;
        if let Err(s) = io_varint_rs(&mut ds.io, ndocs, &mut eb) {
            check_r3(s, &eb);
        }
        if let Err(s) = io_varint_rs(
            &mut ds.io,
            u64::from(((*seg).entry.flags & SIFT_SEG_POSITIONS) != 0),
            &mut eb,
        ) {
            check_r3(s, &eb);
        }
        if let Err(s) = io_varint_rs(&mut ds.io, nf as u64, &mut eb) {
            check_r3(s, &eb);
        }
        if let Err(s) = io_varint_rs(&mut ds.io, 0, &mut eb) {
            check_r3(s, &eb);
        }
        let sink = CSiftSegSink {
            docs: Some(dump_docs_cb),
            term: Some(dump_term_cb),
            postings: Some(dump_postings_cb),
            field_posting_dl: true,
        };
        sift_seg_stream(seg, budget / 2, &sink, (&raw mut ds).cast());
        if ds.ndocs != 0 {
            let msg = format!(
                "sift: segment {} lists {ndocs} live docs but streamed another number",
                (*seg).entry.seg_gen
            );
            eb.status = SiftStatus::ErrInvariant as u32;
            copy_c_field(&mut eb.msg, &mut eb.msg_len, &msg);
            drop(msg);
            r3_host_mcxt_switch(old);
            check_r3(SiftStatus::ErrInvariant, &eb);
        }
        if let Err(s) = io_varint_rs(&mut ds.io, 0, &mut eb) {
            check_r3(s, &eb);
        }
        check_r3(sift_rs_r3_io_flush(&raw mut ds.io, &mut eb), &eb);
        check_r3(r3_host_spool_rewind((*run).spool, &mut eb), &eb);
        r3_host_pfree(buf_raw);
        r3_host_mcxt_switch(old);
        run
    }
}
