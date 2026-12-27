//! Parallel run cuts and range writing (split from `runs_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};

#[cfg(feature = "testing")]
use crate::host::pg_mcxt_current;
#[cfg(feature = "testing")]
use crate::host::pg_mem_sample;
use crate::host::{
    check_interrupts, host_in_temp_mcxt, pg_alloc, pg_spool_budget, pg_spool_close, pg_spool_read,
    pg_spool_rewind, pg_spool_seek, pg_spool_write,
};
use crate::query_api::check_r3;
#[cfg(feature = "testing")]
use crate::runs::runs_api::pg_mcxt_allocated;
use crate::runs::runs_api::{
    CSiftRunPlan, pg_spool_delete, pg_spool_shared_named, run_open_read_status,
    runs_open_and_begin, runs_run_release, runs_spool_export,
};
use crate::runs::{
    CMergeOut, CRunIO, CRunReader, CSiftRun, CSiftTermCut, sift_rs_r3_runs_cuts,
    sift_rs_r3_runs_merge_docs, sift_rs_r3_runs_merge_terms, sift_rs_r3_runs_open_readers,
    sift_rs_r3_runs_seek_range,
};
use crate::seg_abi::CSiftScoreRef;
use crate::writer::CSiftSegmentWriter;

unsafe fn open_samples(
    io: *mut CRunIO,
    win: *mut u8,
    run: *mut CSiftRun,
    pool: *mut c_void,
    plan: *mut CSiftRunPlan,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: prepares sample trailer stream in `io`.
    unsafe {
        let _ = plan;
        let mut sp: *mut c_void = ptr::null_mut();
        crate::try_status!(run_open_read_status(run, &mut sp, eb));
        (*io).buf = win;
        (*io).cap = 2048;
        crate::try_status!(pg_spool_seek(sp, (*run).trailer, eb));
        if !sift_pg_core::sys::runtime::spool::sift_spool_spilled(sp) {
            (*io).spool = sp;
            (*io).phys_off = (*run).trailer;
            return SiftStatus::Ok;
        }
        (*io).spool = pool;
        (*io).phys_off = sift_pg_core::sys::runtime::spool::sift_spool_len(pool);
        let mut left = (*run).storage.len - (*run).trailer;
        while left > 0 {
            let n = (left as usize).min(2048);
            crate::try_status!(pg_spool_read(sp, win.cast(), n, eb));
            crate::try_status!(pg_spool_write(pool, win.cast(), n, eb));
            left -= n as u64;
            if let Err(ist) = check_interrupts(eb) {
                return ist;
            }
        }
        (*io).slice_end = sift_pg_core::sys::runtime::spool::sift_spool_len(pool);
        #[cfg(feature = "testing")]
        {
            (*plan).peak = (*plan).peak.max(pg_mcxt_allocated(pg_mcxt_current()));
            pg_mem_sample();
        }
        runs_run_release(run);
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
pub unsafe fn sift_runs_cuts(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    min_bytes: u64,
    target: c_int,
    plan: &mut CSiftRunPlan,
    name: *const c_char,
) -> c_int {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: chooses balanced term cuts inside a temporary context.
    let (res, ncuts) = unsafe {
        host_in_temp_mcxt(c"sift run cuts", false, |cxt, _e| {
            let mut ios_raw: *mut c_void = ptr::null_mut();
            let mut wins_raw: *mut c_void = ptr::null_mut();
            let mut pool: *mut c_void = ptr::null_mut();
            let mut offsets: *mut c_void = ptr::null_mut();
            let mut ncuts: c_int = 0;
            let mut live: c_int = 0;
            let mut samples: u64 = 0;
            let mut comparisons: u64 = 0;
            let res = (|| -> SiftStatus {
                crate::try_status!(pg_alloc(
                    cxt,
                    (nruns as usize) * size_of::<CRunIO>(),
                    true,
                    false,
                    &mut ios_raw,
                    &mut eb,
                ));
                crate::try_status!(pg_alloc(
                    cxt,
                    (nruns as usize) * 2048,
                    false,
                    false,
                    &mut wins_raw,
                    &mut eb,
                ));
                crate::try_status!(pg_spool_budget(2 * BLCKSZ, &mut pool, &mut eb));
                crate::try_status!(pg_spool_shared_named(
                    (**runs).arena,
                    (**runs).fileset,
                    name,
                    &mut offsets,
                    &mut eb,
                ));
                let ios = ios_raw.cast::<CRunIO>();
                let wins = wins_raw.cast::<u8>();
                let run_list = sift_pg_base::guard::opt_slice(runs, nruns as usize);
                for (i, &run) in run_list.iter().enumerate() {
                    crate::try_status!(open_samples(
                        ios.add(i),
                        wins.add(i * 2048),
                        run,
                        pool,
                        plan,
                        &mut eb,
                    ));
                }
                crate::try_status!(pg_spool_rewind(pool, &mut eb));
                crate::try_status!(sift_pg_base::guard::run_ffi(&mut eb, || {
                    sift_rs_r3_runs_cuts(
                        ios,
                        nruns,
                        min_bytes,
                        target,
                        offsets,
                        (*plan).cuts,
                        &mut ncuts,
                        &mut samples,
                        &mut comparisons,
                        &mut live,
                    )
                }));
                #[cfg(feature = "testing")]
                let merge_peak = {
                    (*plan).samples = samples;
                    (*plan).comparisons = comparisons;
                    (*plan).live = live;
                    (*plan).copied = sift_pg_core::sys::runtime::spool::sift_spool_len(pool);
                    let mp = pg_mcxt_allocated(cxt) + size_of::<CSiftTermCut>();
                    pg_mem_sample();
                    mp
                };
                #[cfg(feature = "testing")]
                for (&r, ioi) in run_list
                    .iter()
                    .zip(sift_pg_base::guard::opt_slice(ios, run_list.len()))
                {
                    let bytes = (*r).storage.len - (*r).trailer;
                    if ioi.nsmp > 0
                        && (*r).storage.mem <= (*r).trailer
                        && (*r).trailer < (*r).storage.len
                    {
                        (*plan).disk += 1;
                    }
                    (*plan).decodes += u64::from(ioi.nsmp);
                    (*plan).reads += if ioi.slice_end != 0 {
                        bytes - (ioi.slice_end - ioi.phys_off)
                    } else {
                        ioi.phys_off - (*r).trailer
                    };
                    (*plan).trailer += bytes;
                }
                for &r in run_list {
                    if !(*r).spool.is_null() {
                        runs_run_release(r);
                    }
                }
                pg_spool_close(pool);
                crate::try_status!(runs_spool_export(offsets, &raw mut (*plan).starts, &mut eb));
                if ncuts == 0 {
                    pg_spool_delete((**runs).arena, (**runs).fileset, name, (*plan).starts);
                }
                #[cfg(feature = "testing")]
                {
                    (*plan).peak = (*plan).peak.max(
                        merge_peak
                            + sift_pg_core::sys::runtime::spool::sift_spool_resident(
                                (*plan).starts,
                            ),
                    ) + size_of::<CSiftRunPlan>();
                }
                SiftStatus::Ok
            })();
            (res, ncuts)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(res, &eb) };
    ncuts
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
pub unsafe fn sift_runs_write_docs(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) -> *mut CSiftSegmentWriter {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: merges doc headers from runs inside a temporary context.
    let (st, sw) = unsafe {
        host_in_temp_mcxt(c"sift run docs", false, |_cxt, _e| {
            let (st1, rd, _positions, mut mo) = runs_open_and_begin(
                runs, nruns, budget, wt, seg_gen, ref_p, mcxt, progress, arg, &mut eb,
            );
            if st1 != SiftStatus::Ok {
                return (st1, ptr::null_mut());
            }
            let sw: *mut CSiftSegmentWriter = mo.sw.cast();
            let st2 = sift_rs_r3_runs_merge_docs(&mut mo, rd, nruns, &mut eb);
            for i in 0..(nruns as usize) {
                runs_run_release(*runs.add(i));
            }
            (st2, sw)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    sw
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
pub unsafe fn sift_runs_write_range(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    starts: *const u64,
    lo: *const CSiftTermCut,
    hi: *const CSiftTermCut,
    rw: *mut CSiftSegmentWriter,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: seeks runs to `lo` and merges terms up to `hi` inside a temporary context.
    let st = unsafe {
        host_in_temp_mcxt(c"sift run range", false, |_cxt, _e| {
            let mut positions = false;
            let mut ndocs: u64 = 0;
            let mut rd: *mut CRunReader = ptr::null_mut();
            let st = (|| -> SiftStatus {
                crate::try_status!(sift_rs_r3_runs_open_readers(
                    runs,
                    nruns,
                    budget,
                    &mut positions,
                    &mut ndocs,
                    &mut rd,
                    &mut eb,
                ));
                crate::try_status!(sift_pg_base::guard::run_ffi(&mut eb, || {
                    sift_rs_r3_runs_seek_range(rd, nruns, starts, lo)
                }));
                let mut mo = MaybeUninit::<CMergeOut>::zeroed().assume_init();
                mo.sw = rw.cast();
                mo.budget = budget;
                sift_rs_r3_runs_merge_terms(rd, nruns, positions, &mut mo, hi, &mut eb)
            })();
            for i in 0..(nruns as usize) {
                runs_run_release(*runs.add(i));
            }
            st
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}
