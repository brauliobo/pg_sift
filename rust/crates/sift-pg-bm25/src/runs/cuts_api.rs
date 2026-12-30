use crate::host::{
    alloc_typed, check_interrupts_err, host_in_temp_mcxt, pg_alloc_res, pg_spool_close,
    spool_budget, spool_export, spool_read, spool_rewind, spool_seek, spool_shared_named,
    spool_write, unwrap_or_raise,
};
#[cfg(feature = "testing")]
use crate::host::{pg_mcxt_current, pg_mem_sample};
use crate::runs::entry::CSiftRunPlan;
#[cfg(feature = "testing")]
use crate::runs::entry::pg_mcxt_allocated;
use crate::runs::entry::{
    pg_spool_delete, run_open_read_res, runs_open_and_begin, runs_run_release,
};
use crate::runs::{
    CMergeOut, CRunIO, CSiftRun, CSiftTermCut, sift_rs_r3_runs_cuts, sift_rs_r3_runs_merge_docs,
    sift_rs_r3_runs_merge_terms, sift_rs_r3_runs_open_readers, sift_rs_r3_runs_seek_range,
};
use crate::seg_abi::CSiftScoreRef;
use crate::writer::CSiftSegmentWriter;
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::mem::size_of;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
unsafe fn open_samples(
    io: &mut CRunIO,
    win: *mut u8,
    run: *mut CSiftRun,
    pool: *mut c_void,
    plan: &mut CSiftRunPlan,
) -> Result<(), SiftError> {
    unsafe {
        let _ = plan;
        let sp = run_open_read_res(run)?;
        let (trailer, storage_len) = {
            let r = &*run;
            (r.trailer, r.storage.len)
        };
        io.buf = win;
        io.cap = 2048;
        spool_seek(sp, trailer)?;
        if !sift_pg_core::sys::runtime::spool::sift_spool_spilled(sp.cast()) {
            io.spool = sp;
            io.phys_off = trailer;
            return Ok(());
        }
        io.spool = pool;
        io.phys_off = sift_pg_core::sys::runtime::spool::sift_spool_len(pool.cast());
        let mut left = storage_len - trailer;
        while left > 0 {
            let n = (left as usize).min(2048);
            spool_read(sp, win.cast(), n)?;
            spool_write(pool, win.cast(), n)?;
            left -= n as u64;
            check_interrupts_err()?;
        }
        io.slice_end = sift_pg_core::sys::runtime::spool::sift_spool_len(pool.cast());
        #[cfg(feature = "testing")]
        {
            plan.peak = plan.peak.max(pg_mcxt_allocated(pg_mcxt_current()));
            pg_mem_sample();
        }
        runs_run_release(run);
        Ok(())
    }
}
pub unsafe fn sift_runs_cuts(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    min_bytes: u64,
    target: c_int,
    plan: &mut CSiftRunPlan,
    name: *const c_char,
) -> c_int {
    unsafe {
        let res = host_in_temp_mcxt(
            c"sift run cuts",
            false,
            |cxt, _e| -> Result<c_int, SiftError> {
                let nr = nruns.max(0) as usize;
                let ios = alloc_typed::<CRunIO>(cxt.cast(), nr, true, false)?;
                let wins = pg_alloc_res::<u8>(cxt.cast(), nr * 2048, false, false)?;
                let pool = spool_budget(2 * BLCKSZ)?;
                let first_run = &*(*runs);
                let offsets = spool_shared_named(first_run.arena, first_run.fileset, name)?;
                let run_list = opt_slice(runs, nr);
                let wins_sl = opt_slice_mut(wins, nr * 2048);
                for (i, (io, &run)) in opt_slice_mut(ios, nr)
                    .iter_mut()
                    .zip(run_list.iter())
                    .enumerate()
                {
                    open_samples(io, wins_sl[i * 2048..].as_mut_ptr(), run, pool, plan)?;
                }
                spool_rewind(pool)?;
                let (mut ncuts, mut live, mut samples, mut comparisons) = (0, 0, 0u64, 0u64);
                sift_rs_r3_runs_cuts(
                    ios,
                    nruns,
                    min_bytes,
                    target,
                    offsets,
                    plan.cuts,
                    &mut ncuts,
                    &mut samples,
                    &mut comparisons,
                    &mut live,
                )?;
                #[cfg(feature = "testing")]
                let merge_peak = {
                    plan.samples = samples;
                    plan.comparisons = comparisons;
                    plan.live = live;
                    plan.copied = sift_pg_core::sys::runtime::spool::sift_spool_len(pool.cast());
                    let mp = pg_mcxt_allocated(cxt.cast()) + size_of::<CSiftTermCut>();
                    pg_mem_sample();
                    mp
                };
                #[cfg(feature = "testing")]
                for (&r_ptr, ioi) in run_list.iter().zip(opt_slice(ios, run_list.len())) {
                    let r = &*r_ptr;
                    let bytes = r.storage.len - r.trailer;
                    if ioi.nsmp > 0 && r.storage.mem <= r.trailer && r.trailer < r.storage.len {
                        plan.disk += 1;
                    }
                    plan.decodes += u64::from(ioi.nsmp);
                    plan.reads += if ioi.slice_end != 0 {
                        bytes - (ioi.slice_end - ioi.phys_off)
                    } else {
                        ioi.phys_off - r.trailer
                    };
                    plan.trailer += bytes;
                }
                for &r in run_list {
                    if !(&*r).spool.is_null() {
                        runs_run_release(r);
                    }
                }
                pg_spool_close(pool);
                plan.starts = spool_export(offsets.cast())?;
                if ncuts == 0 {
                    pg_spool_delete(first_run.arena, first_run.fileset, name, plan.starts);
                }
                #[cfg(feature = "testing")]
                {
                    plan.peak = plan.peak.max(
                        merge_peak
                            + sift_pg_core::sys::runtime::spool::sift_spool_resident(plan.starts),
                    ) + size_of::<CSiftRunPlan>();
                }
                Ok(ncuts)
            },
        );
        unwrap_or_raise(res)
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_runs_write_docs(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut sift_abi::HostMemCtx,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) -> *mut CSiftSegmentWriter {
    unsafe {
        let res = host_in_temp_mcxt(c"sift run docs", false, |_cxt, _e| {
            let (rd, _positions, mut mo) =
                runs_open_and_begin(runs, nruns, budget, wt, seg_gen, ref_p, mcxt, progress, arg)?;
            let sw: *mut CSiftSegmentWriter = mo.sw.cast();
            let r = sift_rs_r3_runs_merge_docs(&mut mo, rd, nruns);
            for &run in opt_slice(runs, nruns.max(0) as usize) {
                runs_run_release(run);
            }
            r.map(|()| sw)
        });
        unwrap_or_raise(res)
    }
}
pub unsafe fn sift_runs_write_range(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    starts: *const u64,
    lo: *const CSiftTermCut,
    hi: *const CSiftTermCut,
    rw: *mut CSiftSegmentWriter,
) {
    unsafe {
        let res = host_in_temp_mcxt(c"sift run range", false, |_cxt, _e| {
            let r = (|| -> Result<(), SiftError> {
                let (rd, positions, _ndocs) = sift_rs_r3_runs_open_readers(runs, nruns, budget)?;
                sift_rs_r3_runs_seek_range(
                    opt_slice_mut(rd, nruns.max(0) as usize),
                    nruns,
                    opt_slice(starts, nruns.max(0) as usize),
                    lo,
                )?;
                let mut mo = CMergeOut {
                    sw: rw.cast(),
                    budget,
                    ..CMergeOut::default()
                };
                sift_rs_r3_runs_merge_terms(rd, nruns, positions, &mut mo, hi)
            })();
            for &run in opt_slice(runs, nruns.max(0) as usize) {
                runs_run_release(run);
            }
            r
        });
        unwrap_or_raise(res);
    }
}
