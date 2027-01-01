use super::index_support::{QueueEndpoint, attach_queue, receive_range, send_range};
use crate::bm25::{sift_sw_begin_emit, sift_sw_begin_spool};
use crate::consts::{KNOB_RANGE_BYTES, MAX_MERGE_FANIN, MAX_RANGES, RANGE_QUEUE_BYTES, RANGES_PER_PARTICIPANT};
use crate::dispatch::io::{pg_spool_delete, spool_export, spool_open, spool_shared_named};
use crate::fst_api::{
    sift_fst_builder_add, sift_fst_builder_bytes, sift_fst_builder_finish_stream, sift_fst_builder_stream,
};
use crate::host::{
    alloc_typed, check_interrupts_err, host_alloc_zero_checked, pg_mcxt_current, pg_mcxt_delete, pg_mem_sample,
    pg_spool_close, spool_read, spool_seek, unwrap_or_raise,
};
use crate::index_access::build::io::fmt_cstr_buf;
pub(crate) use crate::index_access::build::io::{
    build_forget_file_rs, build_home_merge_progress_rs, build_par_adopt_runs_rs, build_par_hand_over_rs,
    build_run_meta_rs, build_run_set_level_rs, build_unique_spool_export_rs, build_unique_spool_write_rs,
    read_unique_part,
};
use crate::index_access::safe_requests::{count_visit, test_setting};
use crate::index_access::shared_build::{BuildShare, BuildStorage, RangeFiles, RunFile, TestStep, Wait};
use crate::index_access::{guarded_call, guarded_status};
use crate::planner_maintenance::pg_syms::shm_mq_detach;
use crate::runs::cuts_api::{sift_runs_cuts, sift_runs_write_docs, sift_runs_write_range};
use crate::runs::entry::{CSiftRunPlan, sift_merge_term_bytes, sift_runs_close, sift_runs_splittable};
use crate::runs::segs_api::{sift_seg_read_plan_add, sift_seg_read_plan_fits, sift_segs_write_range};
use crate::runs::{CSiftRun, CSiftSpoolRef, CSiftTermCut, sift_runs_reader_mem};
use crate::seg_abi::{CSiftScoreRef, CSiftSegment, SIFT_TERM_INLINE, SIFT_TERM_POS};
use crate::seg_api::{
    sift_seg_open_once, sift_segw_adopt_fst, sift_segw_adopt_range, sift_segw_begin_emit, sift_segw_begin_range,
    sift_segw_finish, sift_segw_finish_docs, sift_segw_range_entry, sift_segw_receive_term,
};
use crate::segment::sift_seg_close;
use crate::writer::{CSiftSegmentWriter, sift_segw_range_postings, sift_segw_range_terms, sift_segw_spool};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::DsmSegment;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_MEM_MIN_MAINT_BYTES;
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::shm::bm25_runs::CSegReadPlan;
const RANGE_MESSAGE_BYTES: usize = RANGE_QUEUE_BYTES / 2;
const RANGE_BYTES: u64 = 512 * 1024;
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
    fs: *mut sift_pg_base::sys::pg::FileSet,
    g: c_int,
    r: c_int,
    k: char,
) -> *mut c_void {
    let mut name = [0u8; 48];
    unwrap_or_raise(unsafe { spool_shared_named(arena, fs, fmt_rfile(&mut name, g, r, k)) })
}
#[inline]
pub(crate) unsafe fn mcxt_enter_small(name: &'static core::ffi::CStr) -> (*mut c_void, crate::dispatch::PgMcxtGuard) {
    unsafe {
        let cx = unwrap_or_raise(crate::host::mcxt_create(pg_mcxt_current().as_ref(), name, true));
        let guard = crate::dispatch::PgMcxtGuard::switch(cx);
        (cx.cast(), guard)
    }
}
pub(crate) use crate::query_api::check_r3 as check_st;
#[inline]
fn queue_call<T: Copy + Default>(call: impl FnMut() -> T) -> T {
    unwrap_or_raise(guarded_call(call))
}
struct RangeSend {
    mq: *mut sift_abi::handles::ShmMqHandle,
    used: usize,
    buf: [u8; RANGE_MESSAGE_BYTES],
}
struct RangeRecv {
    mq: *mut sift_abi::handles::ShmMqHandle,
    left: usize,
    at: *const u8,
}
fn rsend_flush(s: &mut RangeSend) {
    unsafe { queue_call(|| send_range(s.mq, &s.buf[..s.used])) };
    s.used = 0;
}
unsafe extern "C" fn rsend_bytes(arg: *mut c_void, data: *const c_void, mut len: usize) {
    unsafe {
        let s = &mut *arg.cast::<RangeSend>();
        let mut p = data.cast::<u8>();
        while len > 0 {
            let n = len.min(RANGE_MESSAGE_BYTES - s.used);
            sift_pg_base::guard::copy_opt(p, s.buf.as_mut_ptr().add(s.used), n);
            s.used += n;
            p = p.add(n);
            len -= n;
            if s.used == RANGE_MESSAGE_BYTES {
                rsend_flush(s);
            }
        }
    }
}
unsafe extern "C" fn rsend_term(arg: *mut c_void, t: *const u8, l: c_int, info: *const SiftTermInfo) {
    unsafe {
        let b = l as u8;
        rsend_bytes(arg, (&raw const b).cast(), 1);
        rsend_bytes(arg, t.cast(), l as usize);
        rsend_bytes(arg, info.cast(), size_of::<SiftTermInfo>());
        if ((*info).flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS) {
            rsend_bytes(arg, (*info).inline_pos.cast(), (*info).pos_len as usize);
        }
    }
}
unsafe extern "C" fn rrecv_bytes(arg: *mut c_void, data: *mut c_void, mut len: usize) {
    unsafe {
        let r = &mut *arg.cast::<RangeRecv>();
        let mut d = data.cast::<u8>();
        while len > 0 {
            if r.left == 0 {
                (r.at, r.left) = queue_call(|| receive_range(r.mq));
            }
            let n = len.min(r.left);
            sift_pg_base::guard::copy_opt(r.at, d, n);
            r.at = r.at.add(n);
            r.left -= n;
            d = d.add(n);
            len -= n;
        }
    }
}
unsafe fn rclose_ent(sh: &BuildShare, g: c_int, i: c_int, ent: *mut c_void) {
    unsafe {
        pg_spool_close(ent);
        if unwrap_or_raise(sh.finish_entries(i)) {
            let BuildStorage { fs, arena, .. } = sh.storage();
            let er = unwrap_or_raise(sh.range(i)).entries;
            let mut nm = [0u8; 48];
            unwrap_or_raise(pg_spool_delete(arena.cast(), fs.cast(), fmt_rfile(&mut nm, g, i, 'e'), er));
        }
    }
}
unsafe fn rwrite_terms(sh: &BuildShare, idx: &HostRel, i: c_int, rw: *mut CSiftSegmentWriter, budget: usize) {
    unsafe {
        let rinfo = unwrap_or_raise(sh.ranges());
        if !(0..rinfo.nranges).contains(&i) {
            unwrap_or_raise(Err(SiftError::invariant(format!("range {i} of {}", rinfo.nranges))))
        }
        let BuildStorage { fs, arena, cut_ptr, seg_ptr, .. } = sh.storage();
        let cuts = cut_ptr.cast::<CSiftTermCut>();
        let lo = if i > 0 { cuts.add((i - 1) as usize) } else { ptr::null() };
        let hi = if i < rinfo.nranges - 1 { cuts.add(i as usize) } else { ptr::null() };
        count_visit(VISIT_WRITE_TERMS);
        if rinfo.nsegs == 0 {
            let starts_ref = unwrap_or_raise(sh.run_starts());
            let mut nm = [0u8; 48];
            let off_sp = unwrap_or_raise(spool_open(arena, fs, fmt_rfile(&mut nm, rinfo.seg_gen, 0, 's'), starts_ref));
            let nruns = rinfo.nruns as usize;
            let nb = nruns * size_of::<u64>();
            let st_raw = unwrap_or_raise(alloc_typed::<u64>(None, nruns, false, false));
            let rs = unwrap_or_raise(alloc_typed::<*mut CSiftRun>(None, nruns, false, false));
            unwrap_or_raise(spool_seek(off_sp, (i as u64) * (nb as u64)));
            unwrap_or_raise(spool_read(off_sp, st_raw.cast(), nb));
            pg_spool_close(off_sp);
            unwrap_or_raise(sh.test_step(TestStep::StartBytes { range: i, bytes: nb as u64 }));
            for k in 0..nruns {
                let rr = host_alloc_zero_checked::<CSiftRun>(None);
                let file = unwrap_or_raise(sh.run(k));
                let run = &mut *rr;
                run.fileset = fs;
                run.worker = file.worker;
                run.id = file.id;
                run.arena = arena;
                run.storage = file.storage;
                rs.add(k).write(rr);
            }
            sift_runs_write_range(rs, rinfo.nruns, budget, st_raw.cast(), lo, hi, rw);
            return;
        }
        let mut segs = [ptr::null_mut::<CSiftSegment>(); MAX_MERGE_FANIN];
        let seg_entries = seg_ptr.cast::<SiftSegEntry>();
        let cxt = pg_mcxt_current();
        for s in 0..(rinfo.nsegs as usize) {
            segs[s] = sift_seg_open_once(&*idx.as_ptr(), seg_entries.add(s), cxt.as_ref());
        }
        sift_segs_write_range(segs.as_mut_ptr(), rinfo.nsegs, budget, lo, hi, rw);
        for s in 0..(rinfo.nsegs as usize) {
            sift_seg_close(segs[s]);
        }
    }
}
pub(crate) fn ranges_write_one_rs(
    sh: &BuildShare,
    idx: &HostRel,
    g: c_int,
    i: c_int,
    budget: usize,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let (cx, old) = mcxt_enter_small(c"sift range");
            let BuildStorage { fs, arena, ref_p, f21, .. } = sh.storage();
            let post = open_range_spool(arena, fs, g, i, 'p');
            let ent = open_range_spool(arena, fs, g, i, 'e');
            let rw = sift_segw_begin_range(
                sift_sw_begin_spool(post),
                ent,
                ref_p.cast(),
                cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                f21,
            );
            sift_segw_spool(&mut *rw, sift_merge_term_bytes(budget));
            rwrite_terms(sh, idx, i, rw, budget);
            let files = RangeFiles {
                postings: unwrap_or_raise(spool_export(post.cast())),
                entries: unwrap_or_raise(spool_export(ent.cast())),
                terms: sift_segw_range_terms(&*rw),
                worker_postings: sift_segw_range_postings(&*rw),
            };
            unwrap_or_raise(sh.finish_range(i, files));
            pg_mem_sample();
            drop(old);
            pg_mcxt_delete(cx.cast());
        })
    }
}
pub(crate) fn ranges_write_fst_rs(sh: &BuildShare, g: c_int) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let (cx, old) = mcxt_enter_small(c"sift range fst");
            let BuildStorage { fs, arena, .. } = sh.storage();
            let mut fnm = [0u8; 48];
            let out = unwrap_or_raise(spool_shared_named(arena, fs, fmt_rfile(&mut fnm, g, 0, 'f')));
            let fst = sift_fst_builder_stream(sift_sw_begin_spool(out));
            let rinfo = unwrap_or_raise(sh.ranges());
            let nr = if rinfo.seg_gen == g { rinfo.nranges } else { 0 };
            let mut ord = 0u64;
            for i in 0..nr {
                unwrap_or_raise(sh.wait(Wait::Range(i)));
                let RangeFiles { entries: er, terms: nterms, .. } = unwrap_or_raise(sh.range(i));
                let mut enm = [0u8; 48];
                let ent = unwrap_or_raise(spool_open(arena, fs, fmt_rfile(&mut enm, g, i, 'e'), er));
                for j in 0..nterms {
                    let mut info = SiftTermInfo::default();
                    let mut term = [0u8; SIFT_MAX_TERM_BYTES];
                    let l = sift_segw_range_entry(ent, term.as_mut_ptr().cast(), &mut info);
                    sift_fst_builder_add(fst, term.as_ptr().cast(), l, ord / (sift_bm25::dict::SIFT_DICT_BLOCK as u64));
                    ord += 1;
                    if ord == 1 {
                        unwrap_or_raise(sh.test_step(TestStep::DictionaryProgress));
                    }
                    if (info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS) {
                        unwrap_or_raise(spool_read(ent, ptr::null_mut(), info.pos_len as usize));
                    }
                    if (j & 1023) == 0 {
                        unwrap_or_raise(check_interrupts_err());
                    }
                }
                rclose_ent(sh, g, i, ent);
            }
            let est = sift_fst_builder_bytes(&*fst);
            sift_fst_builder_finish_stream(fst);
            unwrap_or_raise(sh.set_dictionary(unwrap_or_raise(spool_export(out.cast())), est));
            drop(old);
            pg_mcxt_delete(cx.cast());
            unwrap_or_raise(sh.finish_dictionary());
        })
    }
}
pub(crate) fn ranges_stream_worker_rs(sh: &BuildShare, idx: &HostRel, seg: &DsmSegment) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let rinfo = unwrap_or_raise(sh.ranges());
            let BuildStorage { ref_p, f21, .. } = sh.storage();
            let mq = queue_call(|| attach_queue(sh, QueueEndpoint::Sender { segment: seg }));
            let mut snd = RangeSend { mq, used: 0, buf: [0u8; RANGE_MESSAGE_BYTES] };
            for i in (rinfo.worker_num..rinfo.nranges).step_by(rinfo.writers.max(1) as usize) {
                let (cx, old) = mcxt_enter_small(c"sift resident range");
                let rw = sift_segw_begin_emit(
                    sift_sw_begin_emit(Some(rsend_bytes), (&raw mut snd).cast()),
                    Some(rsend_term),
                    (&raw mut snd).cast(),
                    ref_p.cast(),
                    cx.cast::<sift_abi::HostMemCtx>().as_ref(),
                    f21,
                );
                rwrite_terms(sh, idx, i, rw, rinfo.writer_mem);
                let zero = 0u8;
                rsend_bytes((&raw mut snd).cast(), (&raw const zero).cast(), 1);
                if snd.used > 0 {
                    rsend_flush(&mut snd);
                }
                drop(old);
                pg_mcxt_delete(cx.cast());
            }
            queue_call(|| shm_mq_detach(snd.mq));
            unwrap_or_raise(sh.finish_stream());
        })
    }
}
pub(crate) fn ranges_stitch_plan_fits_rs(sh: &BuildShare) -> Result<bool, SiftError> {
    unsafe {
        let rinfo = sh.ranges()?;
        let BuildStorage { seg_ptr, budget, .. } = sh.storage();
        let mut plan = CSegReadPlan::default();
        let cand = budget.saturating_sub(2 * SIFT_MEM_MIN_MAINT_BYTES);
        let segs = seg_ptr.cast::<SiftSegEntry>();
        for i in 0..(rinfo.nsegs as usize) {
            sift_seg_read_plan_add(&mut plan, segs.add(i));
        }
        Ok(sift_seg_read_plan_fits(&plan, cand))
    }
}
pub(crate) fn ranges_stitch_one_rs(
    sh: &BuildShare,
    writer: &mut CSiftSegmentWriter,
    g: c_int,
    i: c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let rinfo = unwrap_or_raise(sh.ranges());
            let BuildStorage { fs, arena, ref_p, .. } = sh.storage();
            let RangeFiles { postings: pr, entries: er, terms: nterms, worker_postings } = unwrap_or_raise(sh.range(i));
            let (mut pnm, mut enm) = ([0u8; 48], [0u8; 48]);
            let post = unwrap_or_raise(spool_open(arena, fs, fmt_rfile(&mut pnm, g, i, 'p'), pr));
            let ent = unwrap_or_raise(spool_open(arena, fs, fmt_rfile(&mut enm, g, i, 'e'), er));
            if rinfo.nsegs > 0 && i == 0 {
                unwrap_or_raise(sh.test_step(TestStep::MergeSpill));
            }
            sift_segw_adopt_range(writer, post, ent, nterms, ref_p.cast());
            unwrap_or_raise(sh.test_step(TestStep::Postings(worker_postings)));
            rclose_ent(sh, g, i, ent);
            unwrap_or_raise(pg_spool_delete(arena.cast(), fs.cast(), fmt_rfile(&mut pnm, g, i, 'p'), pr));
        })
    }
}
pub(crate) fn ranges_stitch_finish_rs(
    sh: &BuildShare,
    writer: &mut CSiftSegmentWriter,
    g: c_int,
    external_fst: bool,
    entry_out: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let BuildStorage { fs, arena, .. } = sh.storage();
            let mut fref = CSiftSpoolRef::default();
            let mut fnm = [0u8; 48];
            if external_fst {
                unwrap_or_raise(sh.wait(Wait::Dictionary));
                let estimate;
                (fref, estimate) = unwrap_or_raise(sh.dictionary());
                let fst = unwrap_or_raise(spool_open(arena, fs, fmt_rfile(&mut fnm, g, 0, 'f'), fref));
                sift_segw_adopt_fst(writer, fst.cast(), estimate);
            }
            sift_segw_finish(writer, entry_out);
            if external_fst {
                unwrap_or_raise(pg_spool_delete(arena.cast(), fs.cast(), fmt_rfile(&mut fnm, g, 0, 'f'), fref));
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ranges_prepare_write_rs(
    sh: &BuildShare,
    runs: *mut *mut c_void,
    nruns: c_int,
    spool: bool,
    writers: c_int,
    writer_mem: usize,
    sref: &CSiftScoreRef,
    ncuts_out: &mut c_int,
    reader_mem_out: &mut usize,
    splittable_out: &mut bool,
    plan_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let rs = runs.cast::<*mut CSiftRun>();
            let spl = sift_runs_splittable(opt_slice(rs, nruns.max(0) as usize));
            let rmem = sift_runs_reader_mem(nruns);
            *splittable_out = spl;
            *reader_mem_out = rmem;
            *ncuts_out = 0;
            *plan_out = ptr::null_mut();
            if spl && writers > 0 {
                let rinfo = unwrap_or_raise(sh.ranges());
                let BuildStorage { cut_ptr, npart, .. } = sh.storage();
                let knob = test_setting(KNOB_RANGE_BYTES);
                let min_bytes = if knob > 0 { knob as u64 } else { RANGE_BYTES };
                let target = (MAX_RANGES as c_int).min(RANGES_PER_PARTICIPANT * if spool { npart } else { writers });
                let mut pl = <CSiftRunPlan as sift_pg_base::zero::FromZeros>::new_zeroed();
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
                    for (i, &run) in opt_slice(rs, nruns as usize).iter().enumerate() {
                        let CSiftRun { worker, id, storage, .. } = *run;
                        unwrap_or_raise(sh.set_run(i, RunFile { worker, id, storage }));
                    }
                    unwrap_or_raise(sh.set_run_starts(pl.starts));
                    unwrap_or_raise(sh.plan(nruns as usize, 0, writer_mem, sref));
                }
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ranges_exec_write_rs(
    sh: &BuildShare,
    pcxt: *mut c_void,
    idx: &HostRel,
    wt: *mut sift_abi::HostWriteTarget,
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
    entry: &mut SiftSegEntry,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            if spool && !has_attrs {
                unwrap_or_raise(sh.publish_ranges(ncuts, writers, false));
            }
            let BuildStorage { fs, arena, budget, npart, .. } = sh.storage();
            let cx = unwrap_or_raise(crate::index_access::create_sub_mcxt(c"sift segment write", true));
            let rs = runs.cast::<*mut CSiftRun>();
            let sw = sift_runs_write_docs(
                rs,
                nruns,
                budget * (npart as usize),
                wt,
                seg_gen,
                sref,
                cx.as_ref(),
                Some(pcb),
                parg,
            );
            let rinfo;
            if !spool {
                writers = writers.min(ncuts + 1);
                let rv = unwrap_or_raise(alloc_typed::<RangeRecv>(cx.as_ref(), writers as usize, true, false));
                for (w, receiver) in crate::guard::opt_slice_mut(rv, writers as usize).iter_mut().enumerate() {
                    receiver.mq =
                        queue_call(|| attach_queue(sh, QueueEndpoint::Receiver { context: pcxt, worker: w as c_int }));
                }
                sift_segw_finish_docs(sw);
                unwrap_or_raise(sh.publish_ranges(ncuts, writers, true));
                rinfo = unwrap_or_raise(sh.ranges());
                for i in 0..rinfo.nranges {
                    let r = rv.add((i % rinfo.writers) as usize);
                    let mut len = 0u8;
                    rrecv_bytes(r.cast(), (&raw mut len).cast(), 1);
                    while len > 0 {
                        let mut term = [0u8; SIFT_MAX_TERM_BYTES];
                        let mut info = SiftTermInfo::default();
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
                        unwrap_or_raise(sh.test_step(TestStep::Postings(info.df.into())));
                        rrecv_bytes(r.cast(), (&raw mut len).cast(), 1);
                    }
                }
                unwrap_or_raise(sh.wait(Wait::Streams(rinfo.writers)));
                for receiver in opt_slice(rv, rinfo.writers as usize) {
                    let mq = receiver.mq;
                    queue_call(|| shm_mq_detach(mq));
                }
                unwrap_or_raise(sift_runs_close(rs, nruns));
                sift_segw_finish(sw, entry);
            } else {
                if has_attrs {
                    sift_segw_finish_docs(sw);
                    unwrap_or_raise(sh.publish_ranges(ncuts, writers, false));
                }
                unwrap_or_raise(crate::index_access::build::ranges::ranges_stitch_impl(sh, idx, &mut *sw, entry));
                unwrap_or_raise(sift_runs_close(rs, nruns));
                rinfo = unwrap_or_raise(sh.ranges());
            }
            let starts_ref = unwrap_or_raise(sh.run_starts());
            #[cfg(feature = "testing")]
            if let Some(mut pl) = LAST_RUN_PLAN.with(|c| c.borrow_mut().take()) {
                let mut cut_starts_sz = 0u64;
                for i in 0..rinfo.nranges {
                    let (starts, cuts) = unwrap_or_raise(sh.start_bytes(i));
                    pl.reads += starts;
                    cut_starts_sz = cuts;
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
                let _ = crate::bm25::raise_ereport(
                    sift_pg_base::abi::engine::PG_ELEVEL_DEBUG1,
                    0,
                    &msg,
                    None,
                    None,
                    &mut SiftErrBuf::default(),
                );
            }
            let mut nm = [0u8; 48];
            unwrap_or_raise(pg_spool_delete(
                arena.cast(),
                fs.cast(),
                fmt_rfile(&mut nm, rinfo.seg_gen, 0, 's'),
                starts_ref,
            ));
            pg_mcxt_delete(cx);
        })
    }
}
