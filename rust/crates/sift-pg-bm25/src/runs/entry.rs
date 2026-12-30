use crate::SiftSegEntry;
use crate::host::{
    host_in_temp_mcxt, mcxt_create, pg_alloc_res, pg_mcxt_current, pg_mcxt_delete, pg_pfree,
    pg_spool_close, spool_budget, spool_open, spool_shared_named, unwrap_or_raise,
};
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
use sift_abi::{HostMemCtx, HostWriteTarget};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
pub(super) use crate::dispatch::io::pg_spool_delete;
use crate::dispatch::io::{pg_attr_src_try, pg_seg_postings_knob, pg_spool_limit_resident};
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
        let run = &mut *run;
        sift_rs_runs_note_term(
            &raw mut run.maxdf,
            &raw mut run.maxblob,
            &raw mut run.dict,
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
        let total = size_of::<CSiftRun>() + (nfields.max(0) as usize) * size_of::<u64>();
        let run_ptr = unwrap_or_raise(pg_alloc_res::<CSiftRun>(mcxt, total, true, false));
        let run = &mut *run_ptr;
        run.nfields = nfields;
        run.resident_limit = usize::MAX;
        run.fileset = fileset;
        run.arena = arena;
        run.worker = worker;
        run.id = id;
        run_ptr
    }
}
pub unsafe fn run_new_home(
    mcxt: *mut HostMemCtx,
    home: *mut CRunHome,
    fields: c_int,
) -> *mut CSiftRun {
    unsafe {
        let home = &mut *home;
        let id = home.nfiles;
        home.nfiles += 1;
        let run_ptr = run_new(mcxt, home.fileset, home.arena, home.worker, id, fields);
        if home.resident_budget != 0 {
            let reserved = home
                .resident_budget
                .saturating_sub(home.resident_used.min(home.resident_budget));
            (&mut *run_ptr).resident_limit = reserved.max(
                sift_pg_core::sys::runtime::spool::sift_spool_arena_free(home.arena.cast()),
            );
        }
        run_ptr
    }
}
pub(crate) unsafe fn run_open_write_res(run: *mut CSiftRun) -> Result<*mut c_void, SiftError> {
    unsafe {
        let run_ptr = run;
        let run = &mut *run_ptr;
        let sp = if !run.fileset.is_null() {
            let name = fmt_run_file_stack(run.worker, run.id);
            let sp = spool_shared_named(run.arena, run.fileset, name.as_ptr().cast())?;
            pg_spool_limit_resident(sp.cast(), run.resident_limit);
            sp
        } else {
            let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(pg_chunk_mcxt(run_ptr.cast()));
            let res = spool_budget(0);
            drop(_old_mcxt);
            res?
        };
        run.spool = sp;
        Ok(sp)
    }
}
pub unsafe fn run_open_write(run: *mut CSiftRun) -> *mut c_void {
    unwrap_or_raise(unsafe { run_open_write_res(run) })
}
pub(crate) unsafe fn run_open_read_res(run: *mut CSiftRun) -> Result<*mut c_void, SiftError> {
    unsafe {
        let run = &mut *run;
        if run.spool.is_null() {
            let name = fmt_run_file_stack(run.worker, run.id);
            run.spool = spool_open(run.arena, run.fileset, name.as_ptr().cast(), run.storage)?;
        }
        Ok(run.spool)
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
        let run = &mut *run;
        pg_spool_close(run.spool);
        run.spool = ptr::null_mut();
    }
}
unsafe fn merge_to_run_res(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    home: *mut CRunHome,
) -> Result<*mut CSiftRun, SiftError> {
    unsafe {
        let out_ptr = run_new_home(pg_mcxt_current(), home, (&*(*runs)).nfields);
        let cxt = mcxt_create(pg_mcxt_current(), c"sift run merge", true)?;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = (|| -> Result<*mut CSiftRun, SiftError> {
            let mut mo = CMergeOut {
                run: out_ptr,
                home,
                ..CMergeOut::default()
            };
            sift_rs_r3_io_init_write(&raw mut mo.io, out_ptr, budget)?;
            let (rd, positions, ndocs) = sift_rs_r3_runs_open_readers(runs, nruns, budget)?;
            let rd_ref = &*rd;
            (&mut *out_ptr).ndocs = ndocs;
            io_varint_rs(&mut mo.io, ndocs)?;
            io_varint_rs(&mut mo.io, u64::from(positions))?;
            io_varint_rs(&mut mo.io, rd_ref.nf as u64)?;
            io_varint_rs(&mut mo.io, u64::from(rd_ref.attr_layout))?;
            sift_rs_r3_runs_merge_readers(rd, nruns, positions, &mut mo)?;
            let home_ref = &mut *home;
            home_ref.merge_done += (&*out_ptr).ndocs;
            if let Some(cb) = home_ref.progress
                && home_ref.merge_total > 0
            {
                runs_report_progress(
                    cb,
                    home_ref.merge_done.min(home_ref.merge_total),
                    home_ref.merge_total,
                )?;
            }
            sift_rs_r3_run_finish(out_ptr, &raw mut mo.io)?;
            let nf = rd_ref.nf as usize;
            let out_fdl_ptr = out_ptr.add(1).cast::<u64>();
            let out_fdl = opt_slice_mut(out_fdl_ptr, nf);
            let out_ref = &mut *out_ptr;
            for &r_ptr in opt_slice(runs, nruns.max(0) as usize) {
                let r = &mut *r_ptr;
                out_ref.sum_dl += r.sum_dl;
                let r_fdl_ptr = r_ptr.add(1).cast::<u64>();
                let r_fdl = opt_slice(r_fdl_ptr, nf);
                for (dst, &src) in out_fdl.iter_mut().zip(r_fdl.iter()) {
                    *dst += src;
                }
                if home_ref.resident_budget != 0 && r.worker == home_ref.worker {
                    home_ref.resident_used = home_ref.resident_used.saturating_sub(
                        sift_pg_core::sys::runtime::spool::sift_spool_resident(r.storage),
                    );
                }
                run_close_local(r);
                pg_pfree(r_ptr);
            }
            if home_ref.resident_budget != 0 {
                home_ref.resident_used +=
                    sift_pg_core::sys::runtime::spool::sift_spool_resident(out_ref.storage);
            }
            Ok(out_ptr)
        })();
        drop(_old_mcxt);
        pg_mcxt_delete(cxt);
        res
    }
}
pub unsafe fn sift_merge_to_run(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    home: *mut CRunHome,
) -> *mut CSiftRun {
    unwrap_or_raise(unsafe { merge_to_run_res(runs, nruns, budget, home) })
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
    unsafe {
        let nr = nruns as usize;
        let docs = unwrap_or_raise(pg_alloc_res::<u64>(
            pg_mcxt_current(),
            nr * size_of::<u64>(),
            false,
            false,
        ));
        let docs_sl = opt_slice_mut(docs, nr);
        for (slot, &r) in docs_sl.iter_mut().zip(opt_slice(runs, nr).iter()) {
            *slot = (&*r).ndocs;
        }
        let work = sift_pg_core::sys::shm::bm25_runs::sift_rs_shrink_work_docs(
            docs_sl,
            nruns,
            target,
            sift_merge_fanin(budget),
        );
        pg_pfree(docs);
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
    unwrap_or_raise(unsafe {
        sift_rs_r3_runs_shrink(
            opt_slice_mut(runs, nruns.max(0) as usize),
            nruns,
            target,
            sift_merge_fanin(budget),
            |sel, n| merge_to_run_res(sel, n, budget, home),
        )
    });
    target
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn runs_segw_begin(
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    positions: bool,
    nfields: c_int,
    attr_layout: u16,
    budget: usize,
    arena: *mut c_void,
) -> *mut CSiftSegmentWriter {
    unsafe {
        let sw = sift_segw_begin(wt, seg_gen, ref_p, mcxt, positions, budget);
        let attr_src = if attr_layout == 0 {
            crate::host::unwrap_or_raise(pg_attr_src_try(wt, mcxt))
        } else {
            ptr::null_mut()
        };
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
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn runs_open_and_begin(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut HostMemCtx,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) -> Result<(*mut CRunReader, bool, CMergeOut), SiftError> {
    unsafe {
        let (rd, positions, _ndocs) = sift_rs_r3_runs_open_readers(runs, nruns, budget)?;
        let rd_ref = &*rd;
        let sw = runs_segw_begin(
            wt,
            seg_gen,
            ref_p,
            mcxt,
            positions,
            rd_ref.nf,
            rd_ref.attr_layout,
            budget,
            (&*(*runs)).arena,
        );
        let mo = CMergeOut {
            budget,
            sw: sw.cast(),
            ..CMergeOut::default()
        };
        sift_segw_track(&mut *sw, progress, arg);
        Ok((rd, positions, mo))
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_runs_write_tracked(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) {
    unsafe {
        let res = host_in_temp_mcxt(
            c"sift run merge",
            true,
            |cxt, _e| -> Result<(), SiftError> {
                let (rd, positions, mut mo) = runs_open_and_begin(
                    runs,
                    nruns,
                    budget,
                    wt,
                    seg_gen,
                    ref_p,
                    cxt.cast(),
                    progress,
                    arg,
                )?;
                sift_segw_spool(
                    &mut *mo.sw.cast::<CSiftSegmentWriter>(),
                    sift_merge_term_bytes(budget),
                );
                sift_rs_r3_runs_merge_readers(rd, nruns, positions, &mut mo)?;
                sift_segw_finish(mo.sw.cast(), entry);
                for &r in opt_slice(runs, nruns.max(0) as usize) {
                    run_close_local(&mut *r);
                }
                Ok(())
            },
        );
        unwrap_or_raise(res);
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
        sift_runs_write_tracked(
            runs,
            nruns,
            budget,
            wt,
            seg_gen,
            ref_p,
            entry,
            None,
            ptr::null_mut(),
        );
    }
}
pub unsafe fn sift_runs_close(runs: *mut *mut CSiftRun, nruns: c_int) {
    unsafe {
        for &r in opt_slice(runs, nruns.max(0) as usize) {
            run_close_local(&mut *r);
        }
    }
}
pub unsafe fn sift_runs_splittable(runs: &[*mut CSiftRun]) -> bool {
    unsafe {
        for &r in runs {
            let r = &*r;
            if r.trailer == 0 || r.fileset.is_null() {
                return false;
            }
        }
    }
    true
}
