//! Rust orchestration for parallel BM25 build ranges, FST streaming, and stitching.
//!
//! Replaces ~400 C LOC formerly in `src/host_pg/bm25_pg_a_ext.c`, leaving only
//! thin `SIFT_HOST_TRY` PG leaves for `SiftBuildShared` sync/fields and `shm_mq`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;

use crate::bm25::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_current, r3_host_mcxt_delete,
    r3_host_mcxt_switch, r3_host_mem_sample, r3_host_spool_close, r3_host_spool_read,
    r3_host_spool_seek, r3_raise_err,
};
use crate::bm25::host_ops::io_ops::{
    r3_host_spool_delete, r3_host_spool_open, r3_host_spool_shared_named, r3_runs_spool_export,
};
use crate::bm25::pg_a::build_ranges::ranges_publish_impl;
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::{
    Bm25aCall, bm25a_mcxt_create_try, bm25a_phase_visit, bm25a_testing_knob,
};
use crate::bm25::pg_a::host_b::{
    Bm25aRangesInfo, bm25a_leaf_ranges, bm25a_ranges_info, bm25a_ranges_wait_try,
};
use crate::bm25::runs::runs_api::{
    CSiftRunPlan, sift_merge_term_bytes, sift_runs_close, sift_runs_splittable,
};
use crate::bm25::runs::runs_cuts_api::{
    sift_runs_cuts, sift_runs_write_docs, sift_runs_write_range,
};
use crate::bm25::runs::runs_segs_api::{
    sift_seg_read_plan_add, sift_seg_read_plan_fits, sift_segs_write_range,
};
use crate::bm25::runs::{CSiftRun, CSiftSpoolRef, CSiftTermCut, sift_runs_reader_mem};
use crate::bm25::seg_abi::{CSiftScoreRef, CSiftSegment, SIFT_TERM_INLINE, SIFT_TERM_POS};
use crate::bm25::seg_api::{
    sift_seg_open_once, sift_segw_adopt_fst, sift_segw_adopt_range, sift_segw_begin_emit,
    sift_segw_begin_range, sift_segw_finish, sift_segw_finish_docs, sift_segw_range_entry,
    sift_segw_receive_term,
};
use crate::bm25::segment::sift_seg_close;
use crate::bm25::writer::{
    CSiftSegmentWriter, sift_segw_range_postings, sift_segw_range_terms, sift_segw_spool,
};
use crate::bm25_engine::fst_api::{
    sift_fst_builder_add, sift_fst_builder_bytes, sift_fst_builder_finish_stream,
    sift_fst_builder_stream,
};
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::r3_core_ffi::crt::io_stream::{sift_sw_begin_emit, sift_sw_begin_spool};
use crate::tbc_rest_ffi::bm25_runs::CSegReadPlan;

pub(crate) use crate::bm25::pg_a::build_io::{
    build_forget_file_rs, build_home_merge_progress_rs, build_par_adopt_runs_rs,
    build_par_hand_over_rs, build_run_meta_rs, build_run_set_level_rs, build_unique_part_read_rs,
    build_unique_spool_export_rs, build_unique_spool_write_rs, extract_doc_run_io_rs,
};

use crate::abi::consts::SIFT_MEM_MIN_MAINT_BYTES;
use crate::bm25::consts::{
    KNOB_RANGE_BYTES, MAX_MERGE_FANIN, MAX_RANGES, RANGE_QUEUE_BYTES, RANGES_PER_PARTICIPANT,
    WAIT_RANGE_FIN,
};
use crate::bm25::pg_a::build_io::fmt_cstr_buf;

const RANGE_MESSAGE_BYTES: usize = RANGE_QUEUE_BYTES / 2;
const RANGE_BYTES: u64 = 512 * 1024;
const WAIT_FST_FIN: c_int = 4;
const WAIT_STREAM_DONE: c_int = 5;
const VISIT_WRITE_TERMS: c_int = 16;

#[cfg(feature = "testing")]
thread_local! {
    static LAST_RUN_PLAN: core::cell::RefCell<Option<CSiftRunPlan>> =
        const { core::cell::RefCell::new(None) };
}

#[inline]
fn fmt_rfile(buf: &mut [u8; 48], g: c_int, r: c_int, k: char) -> *const c_char {
    fmt_cstr_buf(buf, format_args!("sift-range-{g}-{r}-{k}"))
}

#[inline]
unsafe fn open_range_spool(
    arena: *mut c_void,
    fs: *mut c_void,
    g: c_int,
    r: c_int,
    k: char,
    eb: &mut SiftErrBuf,
) -> *mut c_void {
    let mut name = [0u8; 48];
    let mut sp = ptr::null_mut();
    unsafe {
        check_st(
            r3_host_spool_shared_named(arena, fs, fmt_rfile(&mut name, g, r, k), &mut sp, eb),
            eb,
        );
    }
    sp
}

#[inline]
pub(crate) unsafe fn mcxt_enter_small(
    name: *const c_char,
    eb: &mut SiftErrBuf,
) -> (*mut c_void, *mut c_void) {
    let mut cx = ptr::null_mut();
    unsafe {
        check_st(
            bm25a_mcxt_create_try(r3_host_mcxt_current(), name, true, &mut cx, eb),
            eb,
        );
        let old = r3_host_mcxt_switch(cx);
        (cx, old)
    }
}

#[inline]
pub(crate) unsafe fn check_st(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: caller holds zero live `Drop` locals; diverges to enclosing `SIFT_HOST_TRY`.
        unsafe { r3_raise_err(st, eb) };
    }
}

#[inline]
pub(crate) unsafe fn rng_field(
    sh: *mut c_void,
    sub: i64,
    fill: impl FnOnce(&mut Bm25aCall),
) -> Bm25aCall {
    let mut a = Bm25aCall::default();
    a.p[0] = sh;
    a.i[0] = sub;
    fill(&mut a);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `bm25a_leaf_ranges(11, ...)` is a `SIFT_HOST_TRY`-guarded leaf.
    let st = unsafe { bm25a_leaf_ranges(11, &mut a, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    a
}

#[inline]
pub(crate) unsafe fn sh_ptrs(
    sh: *mut c_void,
) -> (
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    bool,
    usize,
    c_int,
) {
    // SAFETY: `rng_field(sh, 0)` reads `SiftBuildShared` pointers/flags.
    let a = unsafe { rng_field(sh, 0, |_| {}) };
    (
        a.p[1],
        a.p[2],
        a.p[3],
        a.p[4],
        a.p[5],
        a.b[0],
        a.u[0] as usize,
        a.i[1] as c_int,
    )
}

#[inline]
unsafe fn mq_op(sub: i64, fill: impl FnOnce(&mut Bm25aCall)) -> Bm25aCall {
    let mut a = Bm25aCall::default();
    a.i[0] = sub;
    fill(&mut a);
    let mut eb = SiftErrBuf::zeroed();
    let mut out_p = ptr::null_mut();
    let mut out_u = 0u64;
    let st = unsafe {
        crate::bm25::pg_a::core_exec::shm_mq_op_rs(
            sub, a.p[0], a.p[1], a.i[1], a.u[0], &mut out_p, &mut out_u, &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    if sub == 0 || sub == 1 {
        a.p[2] = out_p;
    } else if sub == 3 {
        a.p[1] = out_p;
        a.u[0] = out_u;
    }
    a
}

#[inline]
unsafe fn rwait_checked(sh: *mut c_void, kind: c_int, arg: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `bm25a_ranges_wait_try` is `SIFT_HOST_TRY`-guarded.
    let st = unsafe { bm25a_ranges_wait_try(sh, kind, arg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
}

struct RangeSend {
    mq: *mut c_void,
    used: usize,
    buf: [u8; RANGE_MESSAGE_BYTES],
}

struct RangeRecv {
    mq: *mut c_void,
    left: usize,
    at: *const u8,
}

unsafe fn rsend_flush(s: &mut RangeSend) {
    // SAFETY: sends buffered bytes over `shm_mq` via guarded C leaf.
    let _ = unsafe {
        mq_op(2, |a| {
            a.p[0] = s.mq;
            a.p[1] = s.buf.as_mut_ptr().cast();
            a.u[0] = s.used as u64;
        })
    };
    s.used = 0;
}

unsafe extern "C" fn rsend_bytes(arg: *mut c_void, data: *const c_void, mut len: usize) {
    // SAFETY: `arg` points to a live `RangeSend` and `data[..len]` is readable.
    unsafe {
        let s = &mut *arg.cast::<RangeSend>();
        let mut p = data.cast::<u8>();
        while len > 0 {
            let n = len.min(RANGE_MESSAGE_BYTES - s.used);
            ptr::copy_nonoverlapping(p, s.buf.as_mut_ptr().add(s.used), n);
            s.used += n;
            p = p.add(n);
            len -= n;
            if s.used == RANGE_MESSAGE_BYTES {
                rsend_flush(s);
            }
        }
    }
}

unsafe extern "C" fn rsend_term(
    arg: *mut c_void,
    t: *const u8,
    l: c_int,
    info: *const SiftTermInfo,
) {
    // SAFETY: serializes term header and optional inline positions to `RangeSend`.
    unsafe {
        let b = l as u8;
        rsend_bytes(arg, (&raw const b).cast(), 1);
        rsend_bytes(arg, t.cast(), l as usize);
        rsend_bytes(arg, info.cast(), size_of::<SiftTermInfo>());
        if ((*info).flags & (SIFT_TERM_INLINE | SIFT_TERM_POS))
            == (SIFT_TERM_INLINE | SIFT_TERM_POS)
        {
            rsend_bytes(arg, (*info).inline_pos.cast(), (*info).pos_len as usize);
        }
    }
}

unsafe extern "C" fn rrecv_bytes(arg: *mut c_void, data: *mut c_void, mut len: usize) {
    // SAFETY: `arg` points to a live `RangeRecv` and `data[..len]` is writable.
    unsafe {
        let r = &mut *arg.cast::<RangeRecv>();
        let mut d = data.cast::<u8>();
        while len > 0 {
            if r.left == 0 {
                let res = mq_op(3, |a| a.p[0] = r.mq);
                r.at = res.p[1].cast();
                r.left = res.u[0] as usize;
            }
            let n = len.min(r.left);
            ptr::copy_nonoverlapping(r.at, d, n);
            r.at = r.at.add(n);
            r.left -= n;
            d = d.add(n);
            len -= n;
        }
    }
}

unsafe fn rclose_ent(sh: *mut c_void, g: c_int, i: c_int, ent: *mut c_void) {
    // SAFETY: closes `ent` spool and deletes it if last reader.
    unsafe {
        r3_host_spool_close(ent);
        let last = rng_field(sh, 7, |a| a.i[1] = i64::from(i)).b[0];
        if last {
            let (fs, arena, _, _, _, _, _, _) = sh_ptrs(sh);
            let mut er = CSiftSpoolRef::default();
            let _ = rng_field(sh, 3, |a| {
                a.i[1] = i64::from(i);
                a.p[2] = (&raw mut er).cast();
                a.b[0] = false;
            });
            let mut nm = [0u8; 48];
            r3_host_spool_delete(arena, fs, fmt_rfile(&mut nm, g, i, 'e'), er);
        }
    }
}

unsafe fn rwrite_terms(
    sh: *mut c_void,
    idx: *mut c_void,
    i: c_int,
    rw: *mut CSiftSegmentWriter,
    budget: usize,
) {
    // SAFETY: writes terms of range `i` from runs or segments into `rw`.
    unsafe {
        let mut rinfo = Bm25aRangesInfo::default();
        bm25a_ranges_info(sh, &mut rinfo);
        let (fs, arena, _, cut_ptr, seg_ptr, _, _, _) = sh_ptrs(sh);
        let cuts = cut_ptr.cast::<CSiftTermCut>();
        let lo = if i > 0 {
            cuts.add((i - 1) as usize)
        } else {
            ptr::null()
        };
        let hi = if i < rinfo.nranges - 1 {
            cuts.add(i as usize)
        } else {
            ptr::null()
        };
        bm25a_phase_visit(VISIT_WRITE_TERMS);
        if rinfo.nsegs == 0 {
            let mut eb = SiftErrBuf::zeroed();
            let mut starts_ref = CSiftSpoolRef::default();
            let _ = rng_field(sh, 1, |a| {
                a.p[1] = (&raw mut starts_ref).cast();
                a.b[0] = false;
            });
            let mut nm = [0u8; 48];
            let mut off_sp = ptr::null_mut();
            check_st(
                r3_host_spool_open(
                    arena,
                    fs,
                    fmt_rfile(&mut nm, rinfo.seg_gen, 0, 's'),
                    starts_ref,
                    &mut off_sp,
                    &mut eb,
                ),
                &eb,
            );
            let nruns = rinfo.nruns as usize;
            let nb = nruns * size_of::<u64>();
            let (mut st_raw, mut rs_raw) = (ptr::null_mut(), ptr::null_mut());
            check_st(
                r3_host_alloc(ptr::null_mut(), nb, false, false, &mut st_raw, &mut eb),
                &eb,
            );
            check_st(
                r3_host_alloc(
                    ptr::null_mut(),
                    nruns * size_of::<*mut CSiftRun>(),
                    false,
                    false,
                    &mut rs_raw,
                    &mut eb,
                ),
                &eb,
            );
            check_st(
                r3_host_spool_seek(off_sp, (i as u64) * (nb as u64), &mut eb),
                &eb,
            );
            check_st(r3_host_spool_read(off_sp, st_raw, nb, &mut eb), &eb);
            r3_host_spool_close(off_sp);
            let _ = rng_field(sh, 9, |a| {
                a.i[1] = 1;
                a.i[2] = i64::from(i);
                a.u[0] = nb as u64;
            });
            let rs = rs_raw.cast::<*mut CSiftRun>();
            for k in 0..nruns {
                let mut r_raw = ptr::null_mut();
                check_st(
                    r3_host_alloc(
                        ptr::null_mut(),
                        size_of::<CSiftRun>(),
                        true,
                        false,
                        &mut r_raw,
                        &mut eb,
                    ),
                    &eb,
                );
                let mut sr = CSiftSpoolRef::default();
                let res = rng_field(sh, 4, |a| {
                    a.i[1] = k as i64;
                    a.p[1] = (&raw mut sr).cast();
                    a.b[0] = false;
                });
                let rr = r_raw.cast::<CSiftRun>();
                (*rr).fileset = fs;
                (*rr).worker = res.i[2] as c_int;
                (*rr).id = res.i[3] as c_int;
                (*rr).arena = arena;
                (*rr).storage = sr;
                *rs.add(k) = rr;
            }
            sift_runs_write_range(rs, rinfo.nruns, budget, st_raw.cast(), lo, hi, rw);
            return;
        }
        let mut segs = [ptr::null_mut::<CSiftSegment>(); MAX_MERGE_FANIN];
        let seg_entries = seg_ptr.cast::<SiftSegEntry>();
        let cxt = r3_host_mcxt_current();
        for s in 0..(rinfo.nsegs as usize) {
            segs[s] = sift_seg_open_once(idx, seg_entries.add(s), cxt);
        }
        sift_segs_write_range(segs.as_mut_ptr(), rinfo.nsegs, budget, lo, hi, rw);
        for s in 0..(rinfo.nsegs as usize) {
            sift_seg_close(segs[s]);
        }
    }
}

pub(crate) unsafe fn ranges_write_one_rs(
    sh: *mut c_void,
    idx: *mut c_void,
    g: c_int,
    i: c_int,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: encodes one term range into shared spools inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let (cx, old) = mcxt_enter_small(c"sift range".as_ptr(), &mut eb);
            let (fs, arena, ref_p, _, _, f21, _, _) = sh_ptrs(sh);
            let post = open_range_spool(arena, fs, g, i, 'p', &mut eb);
            let ent = open_range_spool(arena, fs, g, i, 'e', &mut eb);
            let rw =
                sift_segw_begin_range(sift_sw_begin_spool(post).cast(), ent, ref_p.cast(), cx, f21);
            sift_segw_spool(rw, sift_merge_term_bytes(budget));
            rwrite_terms(sh, idx, i, rw, budget);
            let (mut post_ref, mut ent_ref) = (CSiftSpoolRef::default(), CSiftSpoolRef::default());
            check_st(r3_runs_spool_export(post, &mut post_ref, &mut eb), &eb);
            check_st(r3_runs_spool_export(ent, &mut ent_ref, &mut eb), &eb);
            let nterms = sift_segw_range_terms(rw);
            let wpost = sift_segw_range_postings(rw);
            let _ = rng_field(sh, 3, |a| {
                a.i[1] = i64::from(i);
                a.p[1] = (&raw mut post_ref).cast();
                a.p[2] = (&raw mut ent_ref).cast();
                a.u[0] = nterms;
                a.u[1] = wpost;
                a.b[0] = true;
            });
            r3_host_mem_sample();
            r3_host_mcxt_switch(old);
            r3_host_mcxt_delete(cx);
        })
    }
}

pub(crate) unsafe fn ranges_write_fst_rs(
    sh: *mut c_void,
    g: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: streams range entry spools into shared FST spool inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let (cx, old) = mcxt_enter_small(c"sift range fst".as_ptr(), &mut eb);
            let (fs, arena, _, _, _, _, _, _) = sh_ptrs(sh);
            let mut fnm = [0u8; 48];
            let mut out = ptr::null_mut();
            check_st(
                r3_host_spool_shared_named(
                    arena,
                    fs,
                    fmt_rfile(&mut fnm, g, 0, 'f'),
                    &mut out,
                    &mut eb,
                ),
                &eb,
            );
            let fst = sift_fst_builder_stream(sift_sw_begin_spool(out).cast());
            let mut rinfo = Bm25aRangesInfo::default();
            bm25a_ranges_info(sh, &mut rinfo);
            let nr = if rinfo.seg_gen == g { rinfo.nranges } else { 0 };
            let mut ord = 0u64;
            for i in 0..nr {
                rwait_checked(sh, WAIT_RANGE_FIN, i);
                let mut er = CSiftSpoolRef::default();
                let res = rng_field(sh, 3, |a| {
                    a.i[1] = i64::from(i);
                    a.p[2] = (&raw mut er).cast();
                    a.b[0] = false;
                });
                let nterms = res.u[0];
                let mut enm = [0u8; 48];
                let mut ent = ptr::null_mut();
                check_st(
                    r3_host_spool_open(
                        arena,
                        fs,
                        fmt_rfile(&mut enm, g, i, 'e'),
                        er,
                        &mut ent,
                        &mut eb,
                    ),
                    &eb,
                );
                for j in 0..nterms {
                    let mut info = MaybeUninit::<SiftTermInfo>::zeroed().assume_init();
                    let mut term = [0u8; SIFT_MAX_TERM_BYTES];
                    let l = sift_segw_range_entry(ent, term.as_mut_ptr().cast(), &mut info);
                    sift_fst_builder_add(
                        fst,
                        term.as_ptr().cast(),
                        l,
                        ord / (sift_bm25::dict::SIFT_DICT_BLOCK as u64),
                    );
                    ord += 1;
                    if ord == 1 {
                        let _ = rng_field(sh, 9, |a| a.i[1] = 3);
                    }
                    if (info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS))
                        == (SIFT_TERM_INLINE | SIFT_TERM_POS)
                    {
                        check_st(
                            r3_host_spool_read(
                                ent,
                                ptr::null_mut(),
                                info.pos_len as usize,
                                &mut eb,
                            ),
                            &eb,
                        );
                    }
                    if (j & 1023) == 0 {
                        if let Err(s) = check_interrupts(&mut eb) {
                            check_st(s, &eb);
                        }
                    }
                }
                rclose_ent(sh, g, i, ent);
            }
            let est = sift_fst_builder_bytes(fst);
            sift_fst_builder_finish_stream(fst);
            let mut fref = CSiftSpoolRef::default();
            check_st(r3_runs_spool_export(out, &mut fref, &mut eb), &eb);
            let _ = rng_field(sh, 2, |a| {
                a.p[1] = (&raw mut fref).cast();
                a.u[0] = est;
                a.b[0] = true;
            });
            r3_host_mcxt_switch(old);
            r3_host_mcxt_delete(cx);
            let _ = rng_field(sh, 8, |a| a.i[1] = 0);
        })
    }
}

pub(crate) unsafe fn ranges_stream_worker_rs(
    sh: *mut c_void,
    idx: *mut c_void,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: streams resident ranges over `shm_mq` inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let mut rinfo = Bm25aRangesInfo::default();
            bm25a_ranges_info(sh, &mut rinfo);
            let (_, _, ref_p, _, _, f21, _, _) = sh_ptrs(sh);
            let mq = mq_op(1, |a| {
                a.p[0] = sh;
                a.p[1] = seg;
            })
            .p[2];
            let mut snd = RangeSend {
                mq,
                used: 0,
                buf: [0u8; RANGE_MESSAGE_BYTES],
            };
            let mut i = rinfo.worker_num;
            while i < rinfo.nranges {
                let (cx, old) = mcxt_enter_small(c"sift resident range".as_ptr(), &mut eb);
                let rw = sift_segw_begin_emit(
                    sift_sw_begin_emit(Some(rsend_bytes), (&raw mut snd).cast()).cast(),
                    Some(rsend_term),
                    (&raw mut snd).cast(),
                    ref_p.cast(),
                    cx,
                    f21,
                );
                rwrite_terms(sh, idx, i, rw, rinfo.writer_mem);
                let zero = 0u8;
                rsend_bytes((&raw mut snd).cast(), (&raw const zero).cast(), 1);
                if snd.used > 0 {
                    rsend_flush(&mut snd);
                }
                r3_host_mcxt_switch(old);
                r3_host_mcxt_delete(cx);
                i += rinfo.writers;
            }
            let _ = mq_op(4, |a| a.p[0] = snd.mq);
            let _ = rng_field(sh, 8, |a| a.i[1] = 1);
        })
    }
}

pub(crate) unsafe fn ranges_stitch_plan_fits_rs(sh: *const c_void) -> bool {
    // SAFETY: checks whether segment read plan fits leader budget.
    unsafe {
        let mut rinfo = Bm25aRangesInfo::default();
        bm25a_ranges_info(sh, &mut rinfo);
        let (_, _, _, _, seg_ptr, _, budget, _) = sh_ptrs(sh.cast_mut());
        let mut plan = MaybeUninit::<CSegReadPlan>::zeroed().assume_init();
        let cand = budget.saturating_sub(2 * SIFT_MEM_MIN_MAINT_BYTES);
        let segs = seg_ptr.cast::<SiftSegEntry>();
        for i in 0..(rinfo.nsegs as usize) {
            sift_seg_read_plan_add(&mut plan, segs.add(i));
        }
        sift_seg_read_plan_fits(&plan, cand)
    }
}

pub(crate) unsafe fn ranges_stitch_one_rs(
    sh: *mut c_void,
    sw: *mut c_void,
    g: c_int,
    i: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: adopts range `i` postings and entries into `sw` inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let mut rinfo = Bm25aRangesInfo::default();
            bm25a_ranges_info(sh, &mut rinfo);
            let (fs, arena, ref_p, _, _, _, _, _) = sh_ptrs(sh);
            let (mut pr, mut er) = (CSiftSpoolRef::default(), CSiftSpoolRef::default());
            let res = rng_field(sh, 3, |a| {
                a.i[1] = i64::from(i);
                a.p[1] = (&raw mut pr).cast();
                a.p[2] = (&raw mut er).cast();
                a.b[0] = false;
            });
            let (nterms, wpost) = (res.u[0], res.u[1]);
            let (mut pnm, mut enm) = ([0u8; 48], [0u8; 48]);
            let (mut post, mut ent) = (ptr::null_mut(), ptr::null_mut());
            check_st(
                r3_host_spool_open(
                    arena,
                    fs,
                    fmt_rfile(&mut pnm, g, i, 'p'),
                    pr,
                    &mut post,
                    &mut eb,
                ),
                &eb,
            );
            check_st(
                r3_host_spool_open(
                    arena,
                    fs,
                    fmt_rfile(&mut enm, g, i, 'e'),
                    er,
                    &mut ent,
                    &mut eb,
                ),
                &eb,
            );
            if rinfo.nsegs > 0 && i == 0 {
                let _ = rng_field(sh, 9, |a| a.i[1] = 2);
            }
            sift_segw_adopt_range(sw.cast(), post, ent, nterms, ref_p.cast());
            let _ = rng_field(sh, 9, |a| {
                a.i[1] = 0;
                a.u[0] = wpost;
            });
            rclose_ent(sh, g, i, ent);
            r3_host_spool_delete(arena, fs, fmt_rfile(&mut pnm, g, i, 'p'), pr);
        })
    }
}

pub(crate) unsafe fn ranges_stitch_finish_rs(
    sh: *mut c_void,
    sw: *mut c_void,
    g: c_int,
    external_fst: bool,
    entry_out: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: finishes segment writer and adopts external FST spool if enabled.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let (fs, arena, _, _, _, _, _, _) = sh_ptrs(sh);
            let mut fref = CSiftSpoolRef::default();
            let mut fnm = [0u8; 48];
            if external_fst {
                rwait_checked(sh, WAIT_FST_FIN, 0);
                let res = rng_field(sh, 2, |a| {
                    a.p[1] = (&raw mut fref).cast();
                    a.b[0] = false;
                });
                let mut fst = ptr::null_mut();
                check_st(
                    r3_host_spool_open(
                        arena,
                        fs,
                        fmt_rfile(&mut fnm, g, 0, 'f'),
                        fref,
                        &mut fst,
                        &mut eb,
                    ),
                    &eb,
                );
                sift_segw_adopt_fst(sw.cast(), fst, res.u[0]);
            }
            sift_segw_finish(sw.cast(), entry_out);
            if external_fst {
                r3_host_spool_delete(arena, fs, fmt_rfile(&mut fnm, g, 0, 'f'), fref);
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ranges_prepare_write_rs(
    sh: *mut c_void,
    runs: *mut *mut c_void,
    nruns: c_int,
    spool: bool,
    writers: c_int,
    writer_mem: usize,
    sref: *const CSiftScoreRef,
    ncuts_out: *mut c_int,
    reader_mem_out: *mut usize,
    splittable_out: *mut bool,
    plan_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: probes run splittability and computes term cuts inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let rs = runs.cast::<*mut CSiftRun>();
            let spl = sift_runs_splittable(rs, nruns);
            let rmem = sift_runs_reader_mem(nruns);
            *splittable_out = spl;
            *reader_mem_out = rmem;
            *ncuts_out = 0;
            *plan_out = ptr::null_mut();
            if spl && writers > 0 {
                let mut rinfo = Bm25aRangesInfo::default();
                bm25a_ranges_info(sh, &mut rinfo);
                let (_, _, _, cut_ptr, _, _, _, npart) = sh_ptrs(sh);
                let knob = bm25a_testing_knob(KNOB_RANGE_BYTES);
                let min_bytes = if knob > 0 { knob as u64 } else { RANGE_BYTES };
                let target = (MAX_RANGES as c_int)
                    .min(RANGES_PER_PARTICIPANT * if spool { npart } else { writers });
                let mut pl = MaybeUninit::<CSiftRunPlan>::zeroed().assume_init();
                pl.cuts = cut_ptr.cast::<CSiftTermCut>();
                let mut nm = [0u8; 48];
                let nc = sift_runs_cuts(
                    rs,
                    nruns,
                    min_bytes,
                    target,
                    &mut pl,
                    fmt_rfile(&mut nm, rinfo.seg_gen + 1, 0, 's'),
                );
                *ncuts_out = nc;
                #[cfg(feature = "testing")]
                LAST_RUN_PLAN.with(|c| *c.borrow_mut() = Some(pl));
                if nc > 0 {
                    for i in 0..(nruns as usize) {
                        let r = &*(*rs.add(i));
                        let mut sr = r.storage;
                        let _ = rng_field(sh, 4, |a| {
                            a.i[1] = i as i64;
                            a.i[2] = i64::from(r.worker);
                            a.i[3] = i64::from(r.id);
                            a.p[1] = (&raw mut sr).cast();
                            a.b[0] = true;
                        });
                    }
                    let mut st_ref = pl.starts;
                    let _ = rng_field(sh, 1, |a| {
                        a.p[1] = (&raw mut st_ref).cast();
                        a.b[0] = true;
                    });
                    let _ = rng_field(sh, 5, |a| {
                        a.i[1] = i64::from(nruns);
                        a.i[2] = 0;
                        a.u[0] = writer_mem as u64;
                        a.p[1] = sref.cast_mut().cast();
                    });
                }
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ranges_exec_write_rs(
    sh: *mut c_void,
    pcxt: *mut c_void,
    idx: *mut c_void,
    wt: *mut c_void,
    runs: *mut *mut c_void,
    nruns: c_int,
    spool: bool,
    has_attrs: bool,
    ncuts: c_int,
    mut writers: c_int,
    seg_gen: u64,
    sref: *const CSiftScoreRef,
    pcb: unsafe extern "C" fn(*mut c_void, u64),
    parg: *mut c_void,
    entry: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: orchestrates leader range writing/streaming/stitching inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            if spool && !has_attrs {
                ranges_publish_impl(sh, ncuts, writers, false);
            }
            let (fs, arena, _, _, _, _, budget, npart) = sh_ptrs(sh);
            let mut cx = ptr::null_mut();
            check_st(
                bm25a_mcxt_create_try(
                    r3_host_mcxt_current(),
                    c"sift segment write".as_ptr(),
                    true,
                    &mut cx,
                    &mut eb,
                ),
                &eb,
            );
            let rs = runs.cast::<*mut CSiftRun>();
            let sw = sift_runs_write_docs(
                rs,
                nruns,
                budget * (npart as usize),
                wt,
                seg_gen,
                sref,
                cx,
                Some(pcb),
                parg,
            );
            let mut rinfo = Bm25aRangesInfo::default();
            if !spool {
                writers = writers.min(ncuts + 1);
                let mut rv_raw = ptr::null_mut();
                check_st(
                    r3_host_alloc(
                        cx,
                        (writers as usize) * size_of::<RangeRecv>(),
                        true,
                        false,
                        &mut rv_raw,
                        &mut eb,
                    ),
                    &eb,
                );
                let rv = rv_raw.cast::<RangeRecv>();
                for w in 0..writers {
                    (*rv.add(w as usize)).mq = mq_op(0, |a| {
                        a.p[0] = sh;
                        a.p[1] = pcxt;
                        a.i[1] = i64::from(w);
                    })
                    .p[2];
                }
                sift_segw_finish_docs(sw);
                ranges_publish_impl(sh, ncuts, writers, true);
                bm25a_ranges_info(sh, &mut rinfo);
                for i in 0..rinfo.nranges {
                    let r = rv.add((i % rinfo.writers) as usize);
                    let mut len = 0u8;
                    rrecv_bytes(r.cast(), (&raw mut len).cast(), 1);
                    while len > 0 {
                        let mut term = [0u8; SIFT_MAX_TERM_BYTES];
                        let mut info = MaybeUninit::<SiftTermInfo>::zeroed().assume_init();
                        rrecv_bytes(r.cast(), term.as_mut_ptr().cast(), usize::from(len));
                        rrecv_bytes(r.cast(), (&raw mut info).cast(), size_of::<SiftTermInfo>());
                        sift_segw_receive_term(
                            sw,
                            term.as_ptr().cast(),
                            c_int::from(len),
                            &mut info,
                            rrecv_bytes,
                            r.cast(),
                        );
                        let _ = rng_field(sh, 9, |a| {
                            a.i[1] = 0;
                            a.u[0] = u64::from(info.df);
                        });
                        rrecv_bytes(r.cast(), (&raw mut len).cast(), 1);
                    }
                }
                rwait_checked(sh, WAIT_STREAM_DONE, rinfo.writers);
                for w in 0..rinfo.writers {
                    let _ = mq_op(4, |a| a.p[0] = (*rv.add(w as usize)).mq);
                }
                sift_runs_close(rs, nruns);
                sift_segw_finish(sw, entry);
            } else {
                if has_attrs {
                    sift_segw_finish_docs(sw);
                    ranges_publish_impl(sh, ncuts, writers, false);
                }
                if let Err(e) =
                    crate::bm25::pg_a::build_ranges::ranges_stitch_impl(sh, idx, sw.cast(), entry)
                {
                    let st = e.status();
                    let msg = e.to_string();
                    crate::bm25::host::set_err(&mut eb, st, &msg);
                    drop(msg);
                    drop(e);
                    check_st(st, &eb);
                }
                sift_runs_close(rs, nruns);
                bm25a_ranges_info(sh, &mut rinfo);
            }
            let mut starts_ref = CSiftSpoolRef::default();
            let _ = rng_field(sh, 1, |a| {
                a.p[1] = (&raw mut starts_ref).cast();
                a.b[0] = false;
            });
            #[cfg(feature = "testing")]
            if let Some(mut pl) = LAST_RUN_PLAN.with(|c| c.borrow_mut().take()) {
                let mut cut_starts_sz = 0u64;
                for i in 0..rinfo.nranges {
                    let q = rng_field(sh, 9, |a| {
                        a.i[1] = 1;
                        a.i[2] = i64::from(i);
                        a.b[0] = true;
                    });
                    pl.reads += q.u[0];
                    cut_starts_sz = q.u[1];
                }
                let msg = format!(
                    "sift run cuts: {} {} {} {} {} {} {} {} {} {} {} {}",
                    rinfo.writers,
                    nruns,
                    pl.disk,
                    ncuts,
                    pl.samples,
                    pl.live,
                    pl.decodes,
                    pl.comparisons,
                    pl.trailer,
                    pl.reads + pl.copied,
                    pl.copied + starts_ref.len,
                    pl.peak + cut_starts_sz as usize,
                );
                let _ = crate::r3_f1_ct_ffi::f1_host::raise_ereport(
                    crate::r3_f1_ct_ffi::f1_host::PG_ELEVEL_DEBUG1,
                    0,
                    &msg,
                    None,
                    None,
                    &mut eb,
                );
            }
            let mut nm = [0u8; 48];
            r3_host_spool_delete(
                arena,
                fs,
                fmt_rfile(&mut nm, rinfo.seg_gen, 0, 's'),
                starts_ref,
            );
            r3_host_mcxt_delete(cx);
        })
    }
}
