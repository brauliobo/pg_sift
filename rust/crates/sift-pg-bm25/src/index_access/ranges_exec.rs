use super::index_support::{QueueEndpoint, attach_queue, receive_range, send_range};
use crate::bm25::sift_sw_begin_emit;
use crate::consts::{KNOB_RANGE_BYTES, MAX_RANGES, RANGE_QUEUE_BYTES, RANGES_PER_PARTICIPANT};
use crate::fst_api::{
    sift_fst_builder_add, sift_fst_builder_bytes, sift_fst_builder_finish_stream, sift_fst_builder_stream,
};
use crate::host::{
    alloc_typed, check_interrupts_err, host_alloc_zero_checked, pg_mcxt_current, pg_mcxt_delete, pg_mem_sample,
    unwrap_or_raise,
};
use crate::index_access::build::io::fmt_cstr_buf;
pub(crate) use crate::index_access::build::io::{
    build_forget_file_rs, build_home_merge_progress_rs, build_par_adopt_runs_rs, build_par_hand_over_rs,
    build_run_meta_rs, build_run_set_level_rs, build_unique_spool_export_rs, build_unique_spool_write_rs,
    read_unique_part,
};
use crate::index_access::guarded_call;
use crate::index_access::safe_requests::{count_visit, test_setting};
use crate::index_access::shared_build::{BuildShare, BuildStorage, RangeFiles, RunFile, TestStep, Wait};
use crate::planner_maintenance::pg_syms::shm_mq_detach;
use crate::runs::RunSpool;
use crate::runs::cuts_api::{sift_runs_cuts, sift_runs_write_docs, sift_runs_write_range};
use crate::runs::entry::{CSiftRunPlan, sift_merge_term_bytes, sift_runs_close, sift_runs_splittable};
use crate::runs::segs_api::{sift_seg_read_plan_add, sift_seg_read_plan_fits, sift_segs_write_range};
use crate::runs::{CSiftRun, CSiftSpoolRef, sift_runs_reader_mem};
use crate::seg_abi::{CSiftScoreRef, SIFT_TERM_INLINE, SIFT_TERM_POS};
use crate::seg_api::{sift_seg_open_once, sift_segw_finish, sift_segw_finish_docs};
use crate::segment::sift_seg_close;
use crate::writer::{CSiftSegmentWriter, sift_segw_range_postings, sift_segw_range_terms, sift_segw_spool};
use crate::writer::{
    RangeSink, sift_segw_adopt_fst, sift_segw_adopt_range, sift_segw_begin_range, sift_segw_range_entry,
};
use crate::{SiftSegEntry, SiftTermInfo};
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::DsmSegment;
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
fn fmt_rfile(buf: &mut [u8; 48], g: c_int, r: c_int, k: char) -> &CStr {
    fmt_cstr_buf(buf, format_args!("sift-range-{g}-{r}-{k}"))
}
#[inline]
pub(crate) unsafe fn mcxt_enter_small(
    name: &'static core::ffi::CStr,
) -> Result<(*mut c_void, crate::dispatch::PgMcxtGuard), sift_host::SiftError> {
    unsafe {
        let cx = crate::host::mcxt_create(pg_mcxt_current().as_ref(), name, true)?;
        let guard = crate::dispatch::PgMcxtGuard::switch(cx);
        Ok((cx.cast(), guard))
    }
}
pub(crate) use crate::query_api::check_r3 as check_st;
#[inline]
fn queue_call<T: Copy + Default>(call: impl FnMut() -> T) -> T {
    unwrap_or_raise(guarded_call(call))
}
#[derive(Debug)]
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
fn rsend_flush(s: &mut RangeSend) -> Result<(), sift_host::SiftError> {
    unsafe { queue_call(|| send_range(s.mq, &s.buf[..s.used])) };
    s.used = 0;
    Ok(())
}
impl RangeSink for RefCell<RangeSend> {
    fn streaming(&self) -> bool {
        true
    }
    fn write_bytes(&self, mut bytes: &[u8]) -> Result<(), SiftError> {
        let mut sender = self.borrow_mut();
        let s = &mut *sender;
        while !bytes.is_empty() {
            let n = bytes.len().min(s.buf.len() - s.used);
            s.buf[s.used..s.used + n].copy_from_slice(&bytes[..n]);
            s.used += n;
            bytes = &bytes[n..];
            if s.used == s.buf.len() {
                rsend_flush(s)?;
            }
        }
        Ok(())
    }
}
#[sift_pg_base::pg::pg_entry(entry = rsend_bytes_entry, abi = "C")]
unsafe fn rsend_bytes(arg: *mut c_void, data: *const c_void, len: usize) -> Result<(), SiftError> {
    unsafe { (&*arg.cast::<RefCell<RangeSend>>()).write_bytes(opt_slice(data.cast(), len)) }
}
impl RangeRecv {
    fn read(&mut self, mut out: &mut [u8]) -> Result<(), sift_host::SiftError> {
        while !out.is_empty() {
            if self.left == 0 {
                (self.at, self.left) = guarded_call(|| unsafe { receive_range(self.mq) })?;
            }
            let n = out.len().min(self.left);
            // SAFETY: the current queue message remains valid until the next receive.
            unsafe {
                out[..n].copy_from_slice(opt_slice(self.at, n));
                self.at = self.at.add(n);
            }
            self.left -= n;
            out = &mut out[n..];
        }
        Ok(())
    }
}
unsafe fn rclose_ent(sh: &BuildShare, g: c_int, i: c_int, ent: RunSpool) -> Result<(), sift_host::SiftError> {
    unsafe {
        drop(ent);
        if sh.finish_entries(i)? {
            let er = sh.range(i)?.entries;
            sh.files().delete(fmt_rfile(&mut [0; 48], g, i, 'e'), er)?;
        }
    }
    Ok(())
}
unsafe fn rwrite_terms(
    sh: &BuildShare,
    idx: &HostRel,
    i: c_int,
    rw: *mut CSiftSegmentWriter<'_>,
    budget: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rinfo = sh.ranges()?;
        if !(0..rinfo.nranges).contains(&i) {
            Err(SiftError::invariant(format!("range {i} of {}", rinfo.nranges)))?
        }
        let BuildStorage { cut_ptr: cuts, seg_ptr, .. } = sh.storage();
        let lo = if i > 0 { cuts.add((i - 1) as usize) } else { ptr::null() };
        let hi = if i < rinfo.nranges - 1 { cuts.add(i as usize) } else { ptr::null() };
        count_visit(VISIT_WRITE_TERMS);
        if rinfo.nsegs == 0 {
            let starts_ref = sh.run_starts()?;
            let mut nm = [0u8; 48];
            let off_sp = RunSpool::open(sh.files(), fmt_rfile(&mut nm, rinfo.seg_gen, 0, 's'), starts_ref)?;
            let nruns = rinfo.nruns as usize;
            let nb = nruns * size_of::<u64>();
            let st_raw = alloc_typed::<u64>(None, nruns, false, false)?;
            let mut rs = Vec::with_capacity(nruns);
            off_sp.seek((i as u64) * (nb as u64))?;
            off_sp.read(crate::guard::opt_slice_mut(st_raw.cast(), nb))?;
            drop(off_sp);
            sh.test_step(TestStep::StartBytes { range: i, bytes: nb as u64 })?;
            for k in 0..nruns {
                let rr = host_alloc_zero_checked::<CSiftRun>(None);
                let file = sh.run(k)?;
                let run = &mut *rr;
                run.files = sh.files();
                run.worker = file.worker;
                run.id = file.id;
                run.storage = file.storage;
                rs.push(run);
            }
            sift_runs_write_range(&mut rs, budget, opt_slice(st_raw, nruns), lo.as_ref(), hi.as_ref(), &mut *rw)?;
            return Ok(());
        }
        let seg_entries = seg_ptr;
        let cxt = pg_mcxt_current();
        let mut segs = Vec::with_capacity(rinfo.nsegs as usize);
        for entry in opt_slice(seg_entries, rinfo.nsegs as usize) {
            segs.push(&mut *sift_seg_open_once(&*idx.as_ptr(), entry, cxt.as_ref()));
        }
        let result = sift_segs_write_range(&mut segs, budget, lo.as_ref(), hi.as_ref(), &mut *rw);
        for seg in segs {
            sift_seg_close(seg);
        }
        result?;
    }
    Ok(())
}
pub(crate) fn ranges_write_one_rs(
    sh: &BuildShare,
    idx: &HostRel,
    g: c_int,
    i: c_int,
    budget: usize,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| -> Result<_, sift_host::SiftError> {
            Ok({
                let (cx, old) = mcxt_enter_small(c"sift range")?;
                let BuildStorage { ref_p, f21, .. } = sh.storage();
                let files = sh.files();
                let mut post = RunSpool::shared(files, fmt_rfile(&mut [0; 48], g, i, 'p'))?;
                let ent = RunSpool::shared(files, fmt_rfile(&mut [0; 48], g, i, 'e'))?;
                let rw = sift_segw_begin_range(post.begin_stream()?, &ent, &*ref_p.cast(), &*cx.cast(), f21)?;
                sift_segw_spool(&mut *rw, sift_merge_term_bytes(budget));
                rwrite_terms(sh, idx, i, rw, budget)?;
                let files = RangeFiles {
                    terms: sift_segw_range_terms(rw),
                    worker_postings: sift_segw_range_postings(rw),
                    postings: post.export()?,
                    entries: ent.export()?,
                };
                unwrap_or_raise(sh.finish_range(i, files));
                pg_mem_sample();
                drop(old);
                pg_mcxt_delete(cx.cast());
            })
        })
        .flatten()
    }
}
pub(crate) fn ranges_write_fst_rs(sh: &BuildShare, g: c_int) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| -> Result<_, sift_host::SiftError> {
            Ok({
                let (cx, old) = mcxt_enter_small(c"sift range fst")?;
                let files = sh.files();
                let mut out = RunSpool::shared(files, fmt_rfile(&mut [0; 48], g, 0, 'f'))?;
                let fst = sift_fst_builder_stream(out.begin_stream()?);
                let rinfo = unwrap_or_raise(sh.ranges());
                let nr = if rinfo.seg_gen == g { rinfo.nranges } else { 0 };
                let mut ord = 0u64;
                for i in 0..nr {
                    unwrap_or_raise(sh.wait(Wait::Range(i)));
                    let RangeFiles { entries: er, terms: nterms, .. } = unwrap_or_raise(sh.range(i));
                    let ent = RunSpool::open(files, fmt_rfile(&mut [0; 48], g, i, 'e'), er)?;
                    for j in 0..nterms {
                        let mut term = [0u8; SIFT_MAX_TERM_BYTES];
                        let (l, info) = sift_segw_range_entry(&ent, &mut term)?;
                        sift_fst_builder_add(
                            fst,
                            term.as_ptr().cast(),
                            l,
                            ord / (sift_bm25::dict::SIFT_DICT_BLOCK as u64),
                        );
                        ord += 1;
                        if ord == 1 {
                            unwrap_or_raise(sh.test_step(TestStep::DictionaryProgress));
                        }
                        if (info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS) {
                            ent.skip(info.pos_len as usize)?;
                        }
                        if (j & 1023) == 0 {
                            unwrap_or_raise(check_interrupts_err());
                        }
                    }
                    rclose_ent(sh, g, i, ent)?;
                }
                let est = sift_fst_builder_bytes(&*fst);
                sift_fst_builder_finish_stream(fst);
                unwrap_or_raise(sh.set_dictionary(out.export()?, est));
                drop(old);
                pg_mcxt_delete(cx.cast());
                unwrap_or_raise(sh.finish_dictionary());
            })
        })
        .flatten()
    }
}
pub(crate) fn ranges_stream_worker_rs(sh: &BuildShare, idx: &HostRel, seg: &DsmSegment) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| -> Result<_, sift_host::SiftError> {
            Ok({
                let rinfo = unwrap_or_raise(sh.ranges());
                let BuildStorage { ref_p, f21, .. } = sh.storage();
                let mq = queue_call(|| attach_queue(sh, QueueEndpoint::Sender { segment: seg }));
                let snd = RefCell::new(RangeSend { mq, used: 0, buf: [0u8; RANGE_MESSAGE_BYTES] });
                for i in (rinfo.worker_num..rinfo.nranges).step_by(rinfo.writers.max(1) as usize) {
                    let (cx, old) = mcxt_enter_small(c"sift resident range")?;
                    let stream = sift_sw_begin_emit(Some(rsend_bytes_entry), ptr::from_ref(&snd).cast_mut().cast());
                    let rw = sift_segw_begin_range(&mut *stream, &snd, &*ref_p.cast(), &*cx.cast(), f21)?;
                    rwrite_terms(sh, idx, i, rw, rinfo.writer_mem)?;
                    snd.write_bytes(&[0])?;
                    if snd.borrow().used > 0 {
                        rsend_flush(&mut snd.borrow_mut())?;
                    }
                    drop(old);
                    pg_mcxt_delete(cx.cast());
                }
                let mq = snd.into_inner().mq;
                queue_call(|| shm_mq_detach(mq));
                unwrap_or_raise(sh.finish_stream());
            })
        })
        .flatten()
    }
}
pub(crate) fn ranges_stitch_plan_fits_rs(sh: &BuildShare) -> Result<bool, SiftError> {
    unsafe {
        let rinfo = sh.ranges()?;
        let BuildStorage { seg_ptr, budget, .. } = sh.storage();
        let mut plan = CSegReadPlan::default();
        let cand = budget.saturating_sub(2 * SIFT_MEM_MIN_MAINT_BYTES);
        for i in 0..(rinfo.nsegs as usize) {
            sift_seg_read_plan_add(&mut plan, &*seg_ptr.add(i));
        }
        Ok(sift_seg_read_plan_fits(&plan, cand))
    }
}
pub(crate) fn ranges_stitch_one_rs(
    sh: &BuildShare,
    writer: &mut CSiftSegmentWriter<'_>,
    g: c_int,
    i: c_int,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| -> Result<_, sift_host::SiftError> {
            Ok({
                let rinfo = unwrap_or_raise(sh.ranges());
                let BuildStorage { ref_p, .. } = sh.storage();
                let RangeFiles { postings: pr, entries: er, terms: nterms, worker_postings } =
                    unwrap_or_raise(sh.range(i));
                let files = sh.files();
                let mut pnm = [0u8; 48];
                let post = RunSpool::open(files, fmt_rfile(&mut pnm, g, i, 'p'), pr)?;
                let ent = RunSpool::open(files, fmt_rfile(&mut [0; 48], g, i, 'e'), er)?;
                if rinfo.nsegs > 0 && i == 0 {
                    unwrap_or_raise(sh.test_step(TestStep::MergeSpill));
                }
                sift_segw_adopt_range(writer, post, &ent, nterms, &*ref_p.cast())?;
                unwrap_or_raise(sh.test_step(TestStep::Postings(worker_postings)));
                rclose_ent(sh, g, i, ent)?;
                unwrap_or_raise(files.delete(fmt_rfile(&mut pnm, g, i, 'p'), pr));
            })
        })
        .flatten()
    }
}
pub(crate) fn ranges_stitch_finish_rs(
    sh: &BuildShare,
    writer: &mut CSiftSegmentWriter<'_>,
    g: c_int,
    external_fst: bool,
    entry_out: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let files = sh.files();
            let mut fref = CSiftSpoolRef::default();
            let mut fnm = [0u8; 48];
            if external_fst {
                unwrap_or_raise(sh.wait(Wait::Dictionary));
                let estimate;
                (fref, estimate) = unwrap_or_raise(sh.dictionary());
                let fst = unwrap_or_raise(RunSpool::open(files, fmt_rfile(&mut fnm, g, 0, 'f'), fref));
                sift_segw_adopt_fst(writer, fst, estimate);
            }
            sift_segw_finish(writer, entry_out);
            if external_fst {
                unwrap_or_raise(files.delete(fmt_rfile(&mut fnm, g, 0, 'f'), fref));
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
            let mut rs: Vec<_> =
                opt_slice(runs, nruns.max(0) as usize).iter().map(|&run| &mut *run.cast::<CSiftRun>()).collect();
            let spl = sift_runs_splittable(&rs);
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

                let mut nm = [0u8; 48];
                let nc = sift_runs_cuts(
                    &mut rs,
                    min_bytes,
                    target,
                    &mut pl,
                    fmt_rfile(&mut nm, rinfo.seg_gen + 1, 0, 's'),
                    crate::guard::opt_slice_mut(cut_ptr, target.saturating_sub(1).max(0) as usize),
                );
                *ncuts_out = nc;
                #[cfg(feature = "testing")]
                LAST_RUN_PLAN.with(|c| *c.borrow_mut() = Some(pl));
                if nc > 0 {
                    for (i, run) in rs.iter().enumerate() {
                        let CSiftRun { worker, id, storage, .. } = **run;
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
    progress: Option<crate::index_access::build::WriteProgress>,
    entry: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            if spool && !has_attrs {
                unwrap_or_raise(sh.publish_ranges(ncuts, writers, false));
            }
            let BuildStorage { budget, npart, .. } = sh.storage();
            let cx = unwrap_or_raise(crate::index_access::create_sub_mcxt(c"sift segment write", true));
            let mut rs: Vec<_> =
                opt_slice(runs, nruns.max(0) as usize).iter().map(|&run| &mut *run.cast::<CSiftRun>()).collect();
            let sw = unwrap_or_raise(sift_runs_write_docs(
                &mut rs,
                budget * (npart as usize),
                &*wt,
                seg_gen,
                &*sref,
                &*cx,
                progress,
            ));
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
                    let r = &mut *rv.add((i % rinfo.writers) as usize);
                    let mut len = 0u8;
                    unwrap_or_raise(r.read(core::slice::from_mut(&mut len)));
                    while len > 0 {
                        let mut term = [0u8; SIFT_MAX_TERM_BYTES];
                        let term = &mut term[..usize::from(len)];
                        unwrap_or_raise(r.read(term));
                        let mut bytes = [0u8; size_of::<SiftTermInfo>()];
                        unwrap_or_raise(r.read(&mut bytes));
                        let info = SiftTermInfo::from_range_bytes(bytes);
                        unwrap_or_raise(crate::writer::receive_term(&mut *sw, term, info, |out| r.read(out)));
                        unwrap_or_raise(sh.test_step(TestStep::Postings(info.df.into())));
                        unwrap_or_raise(r.read(core::slice::from_mut(&mut len)));
                    }
                }
                unwrap_or_raise(sh.wait(Wait::Streams(rinfo.writers)));
                for receiver in opt_slice(rv, rinfo.writers as usize) {
                    let mq = receiver.mq;
                    queue_call(|| shm_mq_detach(mq));
                }
                unwrap_or_raise(sift_runs_close(&mut rs));
                sift_segw_finish(sw, entry);
            } else {
                if has_attrs {
                    sift_segw_finish_docs(sw);
                    unwrap_or_raise(sh.publish_ranges(ncuts, writers, false));
                }
                unwrap_or_raise(crate::index_access::build::ranges::ranges_stitch_impl(sh, idx, &mut *sw, entry));
                unwrap_or_raise(sift_runs_close(&mut rs));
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
                let _ = crate::bm25::raise_ereport(sift_pg_base::abi::engine::PG_ELEVEL_DEBUG1, 0, &msg, None, None);
            }
            let mut nm = [0u8; 48];
            unwrap_or_raise(sh.files().delete(fmt_rfile(&mut nm, rinfo.seg_gen, 0, 's'), starts_ref));
            pg_mcxt_delete(cx);
        })
    }
}
