use super::{InputIo, RunSpool};
use crate::host::{alloc_typed, check_interrupts_err, host_in_temp_mcxt, pg_alloc_res, unwrap_or_raise};
#[cfg(feature = "testing")]
use crate::host::{pg_mcxt_current, pg_mem_sample};
use crate::runs::entry::CSiftRunPlan;
#[cfg(feature = "testing")]
use crate::runs::entry::pg_mcxt_allocated;
use crate::runs::entry::run_open_read;
use crate::runs::{CSiftRun, CSiftTermCut, MergeOutput, sift_rs_r3_runs_merge_terms, sift_rs_r3_runs_open_readers};
#[cfg(feature = "host-pg")]
use crate::seg_abi::CSiftScoreRef;
use crate::writer::CSiftSegmentWriter;
use core::ffi::{CStr, c_int};
#[cfg(feature = "testing")]
use core::mem::size_of;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
unsafe fn open_samples<'s>(
    io: &mut InputIo<'s>,
    win: &mut [u8],
    run: &'s mut CSiftRun,
    pool: &'s RunSpool,
    _plan: &mut CSiftRunPlan,
) -> Result<(), SiftError> {
    let (trailer, storage_len) = (run.trailer, run.storage.len);
    let sp = unsafe { run_open_read(run) }?;
    io.buf = win.as_mut_ptr();
    io.cap = win.len() as i32;
    sp.seek(trailer)?;
    if sp.spilled() {
        io.spool = Some(pool);
        io.phys_off = pool.len();
        let mut left = storage_len - trailer;
        while left > 0 {
            let n = (left as usize).min(win.len());
            sp.read(&mut win[..n])?;
            pool.write(&win[..n])?;
            left -= n as u64;
            check_interrupts_err()?;
        }
        io.slice_end = pool.len();
        #[cfg(feature = "testing")]
        unsafe {
            _plan.peak = _plan.peak.max(pg_mcxt_allocated(&*pg_mcxt_current()));
            pg_mem_sample();
        }
        drop(run.spool.take());
    } else {
        io.spool = run.spool.as_ref();
        io.phys_off = trailer;
    }
    Ok(())
}
pub unsafe fn sift_runs_cuts(
    runs: &mut [&mut CSiftRun],
    min_bytes: u64,
    target: c_int,
    plan: &mut CSiftRunPlan,
    name: &CStr,
    cuts: &mut [CSiftTermCut],
) -> c_int {
    unsafe {
        let res = host_in_temp_mcxt(c"sift run cuts", false, |cxt| -> Result<c_int, SiftError> {
            let nr = runs.len();
            let ios = alloc_typed::<InputIo<'_>>(Some(cxt), nr, true, false)?.as_mut_ptr().cast::<InputIo<'_>>();
            let wins = pg_alloc_res(Some(cxt), nr * 2048, true, false)?.as_mut_ptr().cast::<u8>();
            let pool = RunSpool::local(2 * BLCKSZ)?;
            let offsets = RunSpool::shared(runs[0].files, name)?;
            #[cfg(feature = "testing")]
            let run_stats: Vec<_> = runs.iter().map(|run| (run.storage, run.trailer)).collect();
            let wins_sl = opt_slice_mut(wins, nr * 2048);
            let ios = opt_slice_mut(ios, nr);
            for ((io, run), win) in ios.iter_mut().zip(runs.iter_mut()).zip(wins_sl.chunks_exact_mut(2048)) {
                open_samples(io, win, run, &pool, plan)?;
            }
            pool.rewind()?;
            let result = super::cuts_shrink::run_cuts(ios, min_bytes, target.max(0) as usize, &offsets)?;
            let ncuts = result.cuts.len() as c_int;
            for (slot, term) in cuts[..result.cuts.len()].iter_mut().zip(&result.cuts) {
                let len = term.len().min(slot.term.len());
                slot.len = len as i32;
                slot.term[..len].copy_from_slice(&term[..len]);
            }
            #[cfg(feature = "testing")]
            let merge_peak = {
                plan.samples = result.total_samples;
                plan.comparisons = result.comparisons;
                plan.live = result.live_cursors;
                plan.copied = pool.len();
                let mp = pg_mcxt_allocated(cxt) + size_of::<CSiftTermCut>();
                pg_mem_sample();
                mp
            };
            #[cfg(feature = "testing")]
            for ((storage, trailer), ioi) in run_stats.into_iter().zip(ios.iter()) {
                let bytes = storage.len - trailer;
                if ioi.nsmp > 0 && storage.mem <= trailer && trailer < storage.len {
                    plan.disk += 1;
                }
                plan.decodes += u64::from(ioi.nsmp);
                plan.reads +=
                    if ioi.slice_end != 0 { bytes - (ioi.slice_end - ioi.phys_off) } else { ioi.phys_off - trailer };
                plan.trailer += bytes;
            }
            for r in runs.iter_mut() {
                drop(r.spool.take());
            }
            drop(pool);
            plan.starts = offsets.export()?;
            if ncuts == 0 {
                runs[0].files.delete(name, plan.starts)?;
            }
            #[cfg(feature = "testing")]
            {
                plan.peak =
                    plan.peak.max(merge_peak + sift_pg_core::sys::runtime::spool::sift_spool_resident(plan.starts))
                        + size_of::<CSiftRunPlan>();
            }
            Ok(ncuts)
        });
        unwrap_or_raise(res)
    }
}
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_runs_write_docs<'cx>(
    runs: &mut [&mut CSiftRun],
    budget: usize,
    wt: &sift_abi::HostWriteTarget,
    seg_gen: u64,
    score: &CSiftScoreRef,
    mcxt: &'cx sift_abi::HostMemCtx,
    progress: Option<crate::index_access::build::WriteProgress>,
) -> Result<&'cx mut CSiftSegmentWriter<'cx>, SiftError> {
    unsafe {
        host_in_temp_mcxt(c"sift run docs", false, |_| {
            let (rd, _, sw) = super::entry::runs_open_and_begin(runs, budget, wt, seg_gen, score, mcxt)?;
            sw.progress = progress;
            let result = super::merge_docs::runs_merge_docs_rs(&mut MergeOutput::Segment(sw), rd);
            for run in runs {
                drop(run.spool.take());
            }
            result.map(|()| sw)
        })
    }
}
pub unsafe fn sift_runs_write_range(
    runs: &mut [&mut CSiftRun],
    budget: usize,
    starts: &[u64],
    lo: Option<&CSiftTermCut>,
    hi: Option<&CSiftTermCut>,
    rw: &mut CSiftSegmentWriter<'_>,
) -> Result<(), SiftError> {
    unsafe {
        host_in_temp_mcxt(c"sift run range", false, |_| {
            let result = (|| {
                let (rd, positions, _) = sift_rs_r3_runs_open_readers(runs, budget)?;
                super::cuts_shrink::seek_range(rd, starts, lo)?;
                sift_rs_r3_runs_merge_terms(rd, positions, &mut MergeOutput::Segment(rw), hi, budget)
            })();
            for run in runs {
                drop(run.spool.take());
            }
            result
        })
    }
}
