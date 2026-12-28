use crate::SiftSegEntry;
use crate::host::{
    host_in_temp_mcxt, pg_alloc, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_switch,
    pg_pfree, pg_spool_budget, pg_spool_close,
};
use crate::query_api::check_r3;
use crate::query_api::checked_call;
/// C-ABI mirror of `RunHome` in `src/bm25/runs.h`.
pub use crate::runs::CRunHome;
use crate::runs::io::io_varint_rs;
use crate::runs::{
    CMergeOut, CRunReader, CSiftRun, CSiftSpoolRef, CSiftTermCut, sift_merge_fanin,
    sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_runs_merge_readers,
    sift_rs_r3_runs_open_readers, sift_rs_r3_runs_shrink,
};
use crate::seg_abi::{CSiftScoreRef, seg_maint_budget};
use crate::seg_api::{
    sift_segw_attrs, sift_segw_begin, sift_segw_captured_attrs, sift_segw_fields, sift_segw_finish,
};
use crate::writer::{CSiftSegmentWriter, sift_segw_spool, sift_segw_track, sift_segw_use_arena};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::shm::bm25_runs::{
    sift_rs_merge_term_bytes, sift_rs_run_file_fmt, sift_rs_runs_note_term, sift_rs_seg_postings,
};
/// C-ABI mirror of `SiftRunPlan` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRunPlan {
    pub cuts: *mut CSiftTermCut,
    pub starts: CSiftSpoolRef,
    #[cfg(feature = "testing")]
    pub samples: u64,
    #[cfg(feature = "testing")]
    pub decodes: u64,
    #[cfg(feature = "testing")]
    pub comparisons: u64,
    #[cfg(feature = "testing")]
    pub trailer: u64,
    #[cfg(feature = "testing")]
    pub reads: u64,
    #[cfg(feature = "testing")]
    pub copied: u64,
    #[cfg(feature = "testing")]
    pub peak: usize,
    #[cfg(feature = "testing")]
    pub disk: c_int,
    #[cfg(feature = "testing")]
    pub live: c_int,
}
sift_pg_base::from_zeros!(CSiftRunPlan);
use crate::dispatch::eval::runs_report_progress;
use crate::dispatch::io::{
    pg_attr_src_try, pg_seg_postings_knob, pg_spool_limit_resident, pg_spool_open,
};
pub(super) use crate::dispatch::io::{pg_spool_delete, pg_spool_shared_named, runs_spool_export};
use crate::dispatch::pg_chunk_mcxt;
#[cfg(feature = "testing")]
pub(super) use crate::dispatch::pg_mcxt_allocated;
#[inline]
pub(super) fn merge_reader_bytes(budget: usize) -> usize {
    budget / 2
}
#[inline]
pub(crate) fn merge_writer_bytes(budget: usize) -> usize {
    budget / 4
}
pub unsafe fn runs_run_note_term(run: *mut CSiftRun, len: c_int, df: u64, posbytes: u64) {
    unsafe {
        sift_rs_runs_note_term(
            &raw mut (*run).maxdf,
            &raw mut (*run).maxblob,
            &raw mut (*run).dict,
            len,
            df,
            posbytes,
        );
    }
}
pub fn sift_seg_postings(budget: usize) -> u64 {
    let knob = pg_seg_postings_knob();
    sift_rs_seg_postings(budget, knob)
}
pub fn sift_merge_term_bytes(budget: usize) -> usize {
    let knob = pg_seg_postings_knob();
    sift_rs_merge_term_bytes(budget, knob)
}
sift_pg_base::pg_backend_local! {
    static RUN_FILE_BUF: core::cell::RefCell<[u8; 32]> = const { core::cell::RefCell::new([0u8; 32]) };
}
fn fmt_run_file_stack(worker: c_int, run: c_int) -> [u8; 32] {
    let mut buf = [0u8; 32];
    unsafe { sift_rs_run_file_fmt(worker, run, buf.as_mut_ptr().cast(), buf.len()) };
    buf
}
pub fn sift_run_file(worker: c_int, run: c_int) -> *const c_char {
    RUN_FILE_BUF.with(|cell| {
        let mut b = cell.borrow_mut();
        unsafe { sift_rs_run_file_fmt(worker, run, b.as_mut_ptr().cast(), b.len()) };
        b.as_ptr().cast::<c_char>()
    })
}
pub unsafe fn run_new(
    mcxt: *mut HostMemCtx,
    fileset: *mut sift_abi::handles::FileSet,
    arena: *mut c_void,
    worker: c_int,
    id: c_int,
    nfields: c_int,
) -> *mut CSiftRun {
    unsafe {
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let total = size_of::<CSiftRun>() + (nfields.max(0) as usize) * size_of::<u64>();
        let st = pg_alloc(mcxt, total, true, false, &mut raw, &mut eb);
        check_r3(st, &eb);
        let run = raw.cast::<CSiftRun>();
        (*run).nfields = nfields;
        (*run).resident_limit = usize::MAX;
        (*run).fileset = fileset;
        (*run).arena = arena;
        (*run).worker = worker;
        (*run).id = id;
        run
    }
}
pub unsafe fn run_new_home(
    mcxt: *mut HostMemCtx,
    home: *mut CRunHome,
    fields: c_int,
) -> *mut CSiftRun {
    unsafe {
        let id = (*home).nfiles;
        (*home).nfiles += 1;
        let run = run_new(
            mcxt,
            (*home).fileset,
            (*home).arena,
            (*home).worker,
            id,
            fields,
        );
        if (*home).resident_budget != 0 {
            let reserved = (*home)
                .resident_budget
                .saturating_sub((*home).resident_used.min((*home).resident_budget));
            (*run).resident_limit = reserved.max(
                sift_pg_core::sys::runtime::spool::sift_spool_arena_free((*home).arena.cast()),
            );
        }
        run
    }
}
pub(crate) unsafe fn run_open_write_status(
    run: *mut CSiftRun,
    out: *mut *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut sp = ptr::null_mut();
        if !(*run).fileset.is_null() {
            let name = fmt_run_file_stack((*run).worker, (*run).id);
            crate::try_status!(pg_spool_shared_named(
                (*run).arena,
                (*run).fileset,
                name.as_ptr().cast(),
                &mut sp,
                eb,
            ));
            pg_spool_limit_resident(sp.cast(), (*run).resident_limit);
        } else {
            let old = pg_mcxt_switch(pg_chunk_mcxt(run.cast()));
            let st = pg_spool_budget(0, &mut sp, eb);
            pg_mcxt_switch(old);
            sift_pg_base::try_status!(st);
        }
        (*run).spool = sp;
        *out = sp;
        SiftStatus::Ok
    }
}
pub unsafe fn run_open_write(run: *mut CSiftRun) -> *mut c_void {
    let mut sp = ptr::null_mut();
    unsafe { checked_call(|eb| run_open_write_status(run, &mut sp, eb)) };
    sp
}
pub(crate) unsafe fn run_open_read_status(
    run: *mut CSiftRun,
    out: *mut *mut c_void,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*run).spool.is_null() {
            let name = fmt_run_file_stack((*run).worker, (*run).id);
            crate::try_status!(pg_spool_open(
                (*run).arena,
                (*run).fileset,
                name.as_ptr().cast(),
                (*run).storage,
                &raw mut (*run).spool,
                eb,
            ));
        }
        *out = (*run).spool;
        SiftStatus::Ok
    }
}
fn run_close_local(run: &mut CSiftRun) {
    unsafe {
        if !run.spool.is_null() {
            pg_spool_close(run.spool);
        }
        if !run.fileset.is_null() {
            let name = fmt_run_file_stack(run.worker, run.id);
            pg_spool_delete(run.arena, run.fileset, name.as_ptr().cast(), run.storage);
        }
    }
}
pub unsafe fn runs_run_release(run: *mut CSiftRun) {
    unsafe {
        pg_spool_close((*run).spool);
        (*run).spool = ptr::null_mut();
    }
}
unsafe fn merge_to_run_status(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    home: *mut CRunHome,
    out_run: *mut *mut CSiftRun,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let out = run_new_home(pg_mcxt_current(), home, (**runs).nfields);
        let mut cxt = ptr::null_mut();
        crate::try_status!(pg_mcxt_create(
            pg_mcxt_current(),
            c"sift run merge".as_ptr(),
            true,
            &mut cxt,
            eb,
        ));
        let old = pg_mcxt_switch(cxt);
        let res = (|| -> SiftStatus {
            let mut mo = CMergeOut::default();
            mo.run = out;
            mo.home = home;
            let (mut positions, mut rd) = (false, ptr::null_mut());
            crate::try_status!(sift_rs_r3_io_init_write(&raw mut mo.io, out, budget, eb));
            crate::try_status!(sift_rs_r3_runs_open_readers(
                runs,
                nruns,
                budget,
                &mut positions,
                &raw mut (*out).ndocs,
                &mut rd,
                eb,
            ));
            if let Err(s) = io_varint_rs(&mut mo.io, (*out).ndocs, eb) {
                return s;
            }
            if let Err(s) = io_varint_rs(&mut mo.io, u64::from(positions), eb) {
                return s;
            }
            if let Err(s) = io_varint_rs(&mut mo.io, (*rd).nf as u64, eb) {
                return s;
            }
            if let Err(s) = io_varint_rs(&mut mo.io, u64::from((*rd).attr_layout), eb) {
                return s;
            }
            crate::try_status!(sift_rs_r3_runs_merge_readers(
                rd, nruns, positions, &mut mo, eb
            ));
            (*home).merge_done += (*out).ndocs;
            if let Some(cb) = (*home).progress
                && (*home).merge_total > 0
            {
                crate::try_status!(runs_report_progress(
                    cb,
                    (*home).merge_done.min((*home).merge_total),
                    (*home).merge_total,
                    eb,
                ));
            }
            crate::try_status!(sift_rs_r3_run_finish(out, &raw mut mo.io, eb));
            let nf = (*rd).nf as usize;
            let out_fdl = out.add(1).cast::<u64>();
            for &r in opt_slice(runs, nruns as usize) {
                (*out).sum_dl += (*r).sum_dl;
                let r_fdl = r.add(1).cast::<u64>();
                for f in 0..nf {
                    *out_fdl.add(f) += *r_fdl.add(f);
                }
                if (*home).resident_budget != 0 && (*r).worker == (*home).worker {
                    (*home).resident_used = (*home).resident_used.saturating_sub(
                        sift_pg_core::sys::runtime::spool::sift_spool_resident((*r).storage),
                    );
                }
                run_close_local(&mut *(r));
                pg_pfree(r);
            }
            if (*home).resident_budget != 0 {
                (*home).resident_used +=
                    sift_pg_core::sys::runtime::spool::sift_spool_resident((*out).storage);
            }
            SiftStatus::Ok
        })();
        pg_mcxt_switch(old);
        pg_mcxt_delete(cxt);
        if res == SiftStatus::Ok {
            *out_run = out;
        }
        res
    }
}
pub unsafe fn sift_merge_to_run(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    home: *mut CRunHome,
) -> *mut CSiftRun {
    let mut out = ptr::null_mut();
    unsafe { checked_call(|eb| merge_to_run_status(runs, nruns, budget, home, &mut out, eb)) };
    out
}
struct ShrinkCtx {
    budget: usize,
    home: *mut CRunHome,
}
unsafe fn shrink_merge_cb(
    arg: *mut c_void,
    sel: *mut *mut CSiftRun,
    n: c_int,
    out: *mut *mut CSiftRun,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = arg.cast::<ShrinkCtx>();
    unsafe { merge_to_run_status(sel, n, (*sc).budget, (*sc).home, out, &mut *eb) }
}
pub unsafe fn sift_shrink_work(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    target: c_int,
    budget: usize,
) -> u64 {
    if nruns <= target {
        return 0;
    }
    let mut docs_raw = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    unsafe {
        check_r3(
            pg_alloc(
                pg_mcxt_current(),
                (nruns as usize) * size_of::<u64>(),
                false,
                false,
                &mut docs_raw,
                &mut eb,
            ),
            &eb,
        );
        let docs = docs_raw.cast::<u64>();
        for i in 0..(nruns as usize) {
            *docs.add(i) = (**runs.add(i)).ndocs;
        }
        let work = sift_pg_core::sys::shm::bm25_runs::sift_rs_shrink_work_docs(
            opt_slice(docs, nruns as usize),
            nruns,
            target,
            sift_merge_fanin(budget),
        );
        pg_pfree(docs_raw);
        work
    }
}
pub unsafe fn sift_shrink_runs(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    target: c_int,
    budget: usize,
    home: *mut CRunHome,
) -> c_int {
    if nruns <= target {
        return nruns;
    }
    let mut sc = ShrinkCtx { budget, home };
    unsafe {
        crate::query_api::checked_result(|| {
            sift_rs_r3_runs_shrink(
                opt_slice_mut(runs, nruns.max(0) as usize),
                nruns,
                target,
                sift_merge_fanin(budget),
                (&raw mut sc).cast(),
                shrink_merge_cb,
            )
        })
    };
    target
}
#[derive(Debug)]
pub struct RunsSegwBeginArgs {
    pub wt: *mut HostWriteTarget,
    pub seg_gen: u64,
    pub ref_p: *const CSiftScoreRef,
    pub mcxt: *mut HostMemCtx,
    pub positions: bool,
    pub nfields: c_int,
    pub attr_layout: u16,
    pub budget: usize,
    pub arena: *mut c_void,
}
pub unsafe fn runs_segw_begin(
    RunsSegwBeginArgs {
        wt,
        seg_gen,
        ref_p,
        mcxt,
        positions,
        nfields,
        attr_layout,
        budget,
        arena,
    }: RunsSegwBeginArgs,
) -> *mut CSiftSegmentWriter {
    let mut eb = SiftErrBuf::default();
    unsafe {
        let sw = sift_segw_begin(wt, seg_gen, ref_p, mcxt, positions, budget);
        let mut attr_src = ptr::null_mut();
        if attr_layout == 0 {
            check_r3(pg_attr_src_try(wt, mcxt, &mut attr_src, &mut eb), &eb);
        }
        sift_segw_use_arena(&mut *sw, arena);
        if !attr_src.is_null() {
            sift_segw_attrs(sw, attr_src.cast());
        } else if attr_layout != 0 {
            sift_segw_captured_attrs(sw, attr_layout);
        }
        if nfields > 0 {
            sift_segw_fields(sw, nfields);
        }
        sw
    }
}
pub(super) struct RunsOpenAndBeginArgs<'a0> {
    pub(super) runs: *mut *mut CSiftRun,
    pub(super) nruns: c_int,
    pub(super) budget: usize,
    pub(super) wt: *mut HostWriteTarget,
    pub(super) seg_gen: u64,
    pub(super) ref_p: *const CSiftScoreRef,
    pub(super) mcxt: *mut HostMemCtx,
    pub(super) progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    pub(super) arg: *mut c_void,
    pub(super) eb: &'a0 mut SiftErrBuf,
}
pub(super) unsafe fn runs_open_and_begin(
    RunsOpenAndBeginArgs {
        runs,
        nruns,
        budget,
        wt,
        seg_gen,
        ref_p,
        mcxt,
        progress,
        arg,
        eb,
    }: RunsOpenAndBeginArgs<'_>,
) -> (SiftStatus, *mut CRunReader, bool, CMergeOut) {
    unsafe {
        let (mut positions, mut ndocs, mut rd) = (false, 0u64, ptr::null_mut());
        let mut mo = CMergeOut::default();
        let st = sift_rs_r3_runs_open_readers(
            runs,
            nruns,
            budget,
            &mut positions,
            &mut ndocs,
            &mut rd,
            eb,
        );
        if st != SiftStatus::Ok {
            return (st, ptr::null_mut(), false, mo);
        }
        let sw = runs_segw_begin(RunsSegwBeginArgs {
            wt,
            seg_gen,
            ref_p,
            mcxt,
            positions,
            nfields: (*rd).nf,
            attr_layout: (*rd).attr_layout,
            budget,
            arena: (**runs).arena,
        });
        mo.budget = budget;
        mo.sw = sw.cast();
        sift_segw_track(&mut *sw, progress, arg);
        (SiftStatus::Ok, rd, positions, mo)
    }
}
pub struct SiftRunsWriteTrackedArgs {
    pub runs: *mut *mut CSiftRun,
    pub nruns: c_int,
    pub budget: usize,
    pub wt: *mut HostWriteTarget,
    pub seg_gen: u64,
    pub ref_p: *const CSiftScoreRef,
    pub entry: *mut SiftSegEntry,
    pub progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    pub arg: *mut c_void,
}
impl core::fmt::Debug for SiftRunsWriteTrackedArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRunsWriteTrackedArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_runs_write_tracked(
    SiftRunsWriteTrackedArgs {
        runs,
        nruns,
        budget,
        wt,
        seg_gen,
        ref_p,
        entry,
        progress,
        arg,
    }: SiftRunsWriteTrackedArgs,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = host_in_temp_mcxt(c"sift run merge", true, |cxt, _e| {
            let (st1, rd, positions, mut mo) = runs_open_and_begin(RunsOpenAndBeginArgs {
                runs,
                nruns,
                budget,
                wt,
                seg_gen,
                ref_p,
                mcxt: cxt.cast(),
                progress,
                arg,
                eb: &mut eb,
            });
            sift_pg_base::try_status!(st1);
            sift_segw_spool(
                &mut *mo.sw.cast::<CSiftSegmentWriter>(),
                sift_merge_term_bytes(budget),
            );
            crate::try_status!(sift_rs_r3_runs_merge_readers(
                rd, nruns, positions, &mut mo, &mut eb
            ));
            sift_segw_finish(mo.sw.cast(), entry);
            for i in 0..(nruns as usize) {
                run_close_local(&mut *(*runs.add(i)));
            }
            SiftStatus::Ok
        });
        check_r3(st, &eb);
    }
}
pub unsafe extern "C" fn sift_runs_write(
    runs: *mut *mut CSiftRun,
    mut nruns: c_int,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    unsafe {
        let mut tmp = <CRunHome as FromZeros>::new_zeroed();
        let budget = seg_maint_budget();
        nruns = sift_shrink_runs(runs, nruns, sift_merge_fanin(budget), budget, &mut tmp);
        sift_runs_write_tracked(SiftRunsWriteTrackedArgs {
            runs,
            nruns,
            budget,
            wt,
            seg_gen,
            ref_p,
            entry,
            progress: None,
            arg: ptr::null_mut(),
        });
    }
}
pub unsafe fn sift_runs_close(runs: *mut *mut CSiftRun, nruns: c_int) {
    unsafe {
        for i in 0..(nruns as usize) {
            run_close_local(&mut *(*runs.add(i)));
        }
    }
}
pub unsafe fn sift_runs_splittable(runs: &[*mut CSiftRun]) -> bool {
    unsafe {
        for &r in runs {
            if (*r).trailer == 0 || (*r).fileset.is_null() {
                return false;
            }
        }
    }
    true
}
