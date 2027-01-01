use crate::SiftSegEntry;
use crate::host::{
    host_in_temp_mcxt, mcxt_create, pg_alloc_res, pg_mcxt_current, pg_mcxt_delete, pg_pfree, unwrap_or_raise,
};
/// C-ABI mirror of `RunHome` in `src/bm25/runs.h`.
pub use crate::runs::CRunHome;
use crate::runs::io::io_varint_rs;
use crate::runs::{
    CRunReader, CSiftRun, CSiftSpoolRef, MergeOutput, sift_merge_fanin, sift_rs_r3_io_init_write,
    sift_rs_r3_run_finish, sift_rs_r3_runs_merge_readers, sift_rs_r3_runs_open_readers,
};
use crate::seg_abi::{CSiftScoreRef, seg_maint_budget};
use crate::seg_api::{sift_segw_fields, sift_segw_finish};
use crate::writer::{CSiftSegmentWriter, sift_segw_spool, sift_segw_use_arena};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::{HostMemCtx, HostWriteTarget};
use sift_host::SiftError;

use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::shm::bm25_runs::{
    BLOB_POSTING_BYTES, DICT_ENTRY_BYTES, sift_rs_merge_term_bytes, sift_rs_seg_postings,
};
/// C-ABI mirror of `SiftRunPlan` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRunPlan {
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
use super::RunFiles;
use super::RunSpool;
use crate::dispatch::eval::runs_report_progress;
use crate::dispatch::io::pg_seg_postings_knob;
use crate::dispatch::pg_chunk_mcxt;
#[cfg(feature = "testing")]
pub(super) use crate::dispatch::pg_mcxt_allocated;
use core::ptr::NonNull;
#[inline]
pub(super) fn merge_reader_bytes(budget: usize) -> usize {
    budget / 2
}
#[inline]
pub(crate) fn merge_writer_bytes(budget: usize) -> usize {
    budget / 4
}
pub fn runs_run_note_term(run: &mut CSiftRun, len: c_int, df: u64, posbytes: u64) {
    run.maxdf = run.maxdf.max(df);
    run.maxblob = run.maxblob.max(df.saturating_mul(BLOB_POSTING_BYTES).saturating_add(posbytes));
    run.dict = run.dict.saturating_add((len.max(0) as u64).saturating_add(DICT_ENTRY_BYTES));
}
pub fn sift_seg_postings(budget: usize) -> u64 {
    let knob = pg_seg_postings_knob();
    sift_rs_seg_postings(budget, knob)
}
pub fn sift_merge_term_bytes(budget: usize) -> usize {
    let knob = pg_seg_postings_knob();
    sift_rs_merge_term_bytes(budget, knob)
}
pub fn sift_run_file(worker: c_int, run: c_int) -> std::ffi::CString {
    sift_pg_base::cstr::cstring_lossy(format!("sift-run-{worker}-{run}"))
}
pub unsafe fn run_new(
    mcxt: Option<&HostMemCtx>,
    files: RunFiles,
    worker: c_int,
    id: c_int,
    nfields: c_int,
) -> *mut CSiftRun {
    unsafe {
        let total = size_of::<CSiftRun>();
        let run_ptr = unwrap_or_raise(pg_alloc_res::<CSiftRun>(mcxt, total, true, false));
        let run = &mut *run_ptr;
        run.nfields = nfields;
        run.resident_limit = usize::MAX;
        run.files = files;
        run.worker = worker;
        run.id = id;
        run_ptr
    }
}
pub unsafe fn run_new_home(mcxt: Option<&HostMemCtx>, home: &mut CRunHome, fields: c_int) -> *mut CSiftRun {
    unsafe {
        let id = home.nfiles;
        home.nfiles += 1;
        let run_ptr = run_new(
            mcxt,
            RunFiles { fileset: NonNull::new(home.fileset), arena: NonNull::new(home.arena.cast()) },
            home.worker,
            id,
            fields,
        );
        if home.resident_budget != 0 {
            let reserved = home.resident_budget.saturating_sub(home.resident_used.min(home.resident_budget));
            (&mut *run_ptr).resident_limit =
                reserved.max(sift_pg_core::sys::runtime::spool::sift_spool_arena_free(home.arena.cast()));
        }
        run_ptr
    }
}
pub(super) unsafe fn run_open_write(run: &CSiftRun) -> Result<RunSpool, SiftError> {
    unsafe {
        if run.files.fileset.is_none() {
            let _context =
                crate::dispatch::PgMcxtGuard::switch(pg_chunk_mcxt(core::ptr::from_ref(run).cast_mut().cast()));
            return RunSpool::local(0);
        }
        let name = sift_run_file(run.worker, run.id);
        let mut sp = RunSpool::shared(run.files, &name)?;
        sp.limit(run.resident_limit)?;
        Ok(sp)
    }
}
pub(super) unsafe fn run_open_read(run: &mut CSiftRun) -> Result<&RunSpool, SiftError> {
    if run.spool.is_none() {
        let name = sift_run_file(run.worker, run.id);
        let sp = unsafe { RunSpool::open(run.files, &name, run.storage) }?;
        run.spool = Some(sp);
    }
    run.spool.as_ref().ok_or_else(|| SiftError::invariant("sift: missing build run storage"))
}
fn run_close_local(run: &mut CSiftRun) -> Result<(), SiftError> {
    drop(run.spool.take());
    unsafe {
        if run.files.fileset.is_some() {
            let name = sift_run_file(run.worker, run.id);
            run.files.delete(&name, run.storage)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_merge_to_run<'cx>(
    mut runs: Vec<&'cx mut CSiftRun>,
    budget: usize,
    home: &mut CRunHome,
) -> Result<&'cx mut CSiftRun, SiftError> {
    unsafe {
        let out = &mut *run_new_home(pg_mcxt_current().as_ref(), home, runs[0].nfields);
        let cxt = mcxt_create(pg_mcxt_current().as_ref(), c"sift run merge", true)?;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = (|| -> Result<(), SiftError> {
            let mut io = super::CRunIO::default();
            sift_rs_r3_io_init_write(&mut io, out, budget)?;
            let (rd, positions, ndocs) = sift_rs_r3_runs_open_readers(&mut runs, budget)?;
            let rd_ref = &rd[0];
            let nf = rd_ref.nf as usize;
            out.ndocs = ndocs;
            io_varint_rs(&mut io, ndocs)?;
            io_varint_rs(&mut io, u64::from(positions))?;
            io_varint_rs(&mut io, rd_ref.nf as u64)?;
            io_varint_rs(&mut io, u64::from(rd_ref.attr_layout))?;
            let mut mo = MergeOutput::Run { run: out, home: &*home, io: &mut io, prev: 0 };
            sift_rs_r3_runs_merge_readers(rd, positions, &mut mo, budget)?;
            let home_ref = home;
            home_ref.merge_done += out.ndocs;
            if let Some(cb) = home_ref.progress
                && home_ref.merge_total > 0
            {
                runs_report_progress(cb, home_ref.merge_done.min(home_ref.merge_total), home_ref.merge_total)?;
            }
            sift_rs_r3_run_finish(out, &mut io)?;
            let out_ref = &mut *out;
            for r in runs {
                out_ref.sum_dl += r.sum_dl;
                for (dst, &src) in out_ref.sum_fdl[..nf].iter_mut().zip(&r.sum_fdl) {
                    *dst += src;
                }
                if home_ref.resident_budget != 0 && r.worker == home_ref.worker {
                    home_ref.resident_used = home_ref
                        .resident_used
                        .saturating_sub(sift_pg_core::sys::runtime::spool::sift_spool_resident(r.storage));
                }
                run_close_local(r)?;
                pg_pfree(r);
            }
            if home_ref.resident_budget != 0 {
                home_ref.resident_used += sift_pg_core::sys::runtime::spool::sift_spool_resident(out_ref.storage);
            }
            Ok(())
        })();
        drop(_old_mcxt);
        pg_mcxt_delete(cxt);
        res?;
        Ok(out)
    }
}
pub fn sift_shrink_work(docs: &[u64], target: c_int, budget: usize) -> u64 {
    sift_bm25::seg_read_plan::sift_rs_shrink_work_docs(docs, docs.len() as i32, target, sift_merge_fanin(budget))
}
pub unsafe fn sift_shrink_runs<'cx>(
    runs: Vec<&'cx mut CSiftRun>,
    target: c_int,
    budget: usize,
    home: &mut CRunHome,
) -> Result<Vec<&'cx mut CSiftRun>, SiftError> {
    super::cuts_shrink::shrink_runs(runs, target.max(0) as usize, sift_merge_fanin(budget) as usize, |inputs| unsafe {
        sift_merge_to_run(inputs, budget, home)
    })
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn runs_segw_begin<'cx>(
    wt: &HostWriteTarget,
    seg_gen: u64,
    score: &CSiftScoreRef,
    mcxt: &'cx HostMemCtx,
    positions: bool,
    nfields: c_int,
    attr_layout: u16,
    budget: usize,
    files: RunFiles,
) -> Result<&'cx mut CSiftSegmentWriter<'cx>, SiftError> {
    unsafe {
        let sw = crate::writer::sift_rs_r3_segw_begin(wt, seg_gen, score, mcxt, positions, budget)?;
        sift_segw_use_arena(sw, files.arena);
        crate::writer::configure_columns(sw, attr_layout)?;
        if nfields > 0 {
            sift_segw_fields(sw, nfields);
        }
        Ok(sw)
    }
}
pub(super) unsafe fn runs_open_and_begin<'a, 'cx>(
    runs: &'a mut [&mut CSiftRun],
    budget: usize,
    wt: &HostWriteTarget,
    seg_gen: u64,
    score: &CSiftScoreRef,
    mcxt: &'cx HostMemCtx,
) -> Result<(&'a mut [CRunReader<'a>], bool, &'cx mut CSiftSegmentWriter<'cx>), SiftError> {
    unsafe {
        let files = runs[0].files;
        let (rd, positions, _) = sift_rs_r3_runs_open_readers(runs, budget)?;
        let sw = runs_segw_begin(wt, seg_gen, score, mcxt, positions, rd[0].nf, rd[0].attr_layout, budget, files)?;
        Ok((rd, positions, sw))
    }
}
pub unsafe fn sift_runs_write(
    runs: Vec<&mut CSiftRun>,
    wt: &HostWriteTarget,
    seg_gen: u64,
    score: &CSiftScoreRef,
    entry: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    unsafe {
        let mut tmp = CRunHome::new_zeroed();
        let budget = seg_maint_budget();
        let mut runs = sift_shrink_runs(runs, sift_merge_fanin(budget), budget, &mut tmp)?;
        host_in_temp_mcxt(c"sift run merge", true, |cxt| {
            let (rd, positions, sw) = runs_open_and_begin(&mut runs, budget, wt, seg_gen, score, cxt)?;
            sift_segw_spool(sw, sift_merge_term_bytes(budget));
            sift_rs_r3_runs_merge_readers(rd, positions, &mut MergeOutput::Segment(sw), budget)?;
            sift_segw_finish(sw, entry);
            sift_runs_close(&mut runs)
        })
    }
}
pub fn sift_runs_close(runs: &mut [&mut CSiftRun]) -> Result<(), SiftError> {
    runs.iter_mut().try_for_each(|run| run_close_local(run))
}
pub fn sift_runs_splittable(runs: &[&mut CSiftRun]) -> bool {
    runs.iter().all(|r| r.trailer != 0 && r.files.fileset.is_some())
}
