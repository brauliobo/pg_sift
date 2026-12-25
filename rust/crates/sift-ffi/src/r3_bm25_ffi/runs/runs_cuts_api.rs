//! Parallel run cuts and range writing (split from `runs_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
#[cfg(feature = "testing")]
use crate::r3_bm25_ffi::host::r3_host_mcxt_current;
#[cfg(feature = "testing")]
use crate::r3_bm25_ffi::host::r3_host_mem_sample;
use crate::r3_bm25_ffi::host::{
    check_interrupts, host_in_temp_mcxt, r3_host_alloc, r3_host_spool_budget, r3_host_spool_close,
    r3_host_spool_len, r3_host_spool_read, r3_host_spool_rewind, r3_host_spool_seek,
    r3_host_spool_write,
};
use crate::r3_bm25_ffi::runs::runs_api::{
    CSiftRunPlan, r3_host_spool_delete, r3_host_spool_shared_named, r3_host_spool_spilled,
    r3_runs_spool_export, run_open_read_status, runs_open_and_begin, runs_run_release,
};
#[cfg(feature = "testing")]
use crate::r3_bm25_ffi::runs::runs_api::{r3_host_mcxt_allocated, r3_host_spool_resident};
use crate::r3_bm25_ffi::runs::{
    CMergeOut, CRunIO, CRunReader, CSiftRun, CSiftTermCut, sift_rs_r3_runs_cuts,
    sift_rs_r3_runs_merge_docs, sift_rs_r3_runs_merge_terms, sift_rs_r3_runs_open_readers,
    sift_rs_r3_runs_seek_range,
};
use crate::r3_bm25_ffi::seg_abi::CSiftScoreRef;
use crate::r3_bm25_ffi::writer::CSiftSegmentWriter;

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
        let st1 = run_open_read_status(run, &mut sp, eb);
        if st1 != SiftStatus::Ok {
            return st1;
        }
        (*io).buf = win;
        (*io).cap = 2048;
        let st2 = r3_host_spool_seek(sp, (*run).trailer, eb);
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if !r3_host_spool_spilled(sp) {
            (*io).spool = sp;
            (*io).phys_off = (*run).trailer;
            return SiftStatus::Ok;
        }
        (*io).spool = pool;
        (*io).phys_off = r3_host_spool_len(pool);
        let mut left = (*run).storage.len - (*run).trailer;
        while left > 0 {
            let n = (left as usize).min(2048);
            let st_r = r3_host_spool_read(sp, win.cast(), n, eb);
            if st_r != SiftStatus::Ok {
                return st_r;
            }
            let st_w = r3_host_spool_write(pool, win.cast(), n, eb);
            if st_w != SiftStatus::Ok {
                return st_w;
            }
            left -= n as u64;
            if let Err(ist) = check_interrupts(eb) {
                return ist;
            }
        }
        (*io).slice_end = r3_host_spool_len(pool);
        #[cfg(feature = "testing")]
        {
            (*plan).peak = (*plan)
                .peak
                .max(r3_host_mcxt_allocated(r3_host_mcxt_current()));
            r3_host_mem_sample();
        }
        runs_run_release(run);
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_cuts(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    min_bytes: u64,
    target: c_int,
    plan: *mut CSiftRunPlan,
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
                let s1 = r3_host_alloc(
                    cxt,
                    (nruns as usize) * size_of::<CRunIO>(),
                    true,
                    false,
                    &mut ios_raw,
                    &mut eb,
                );
                if s1 != SiftStatus::Ok {
                    return s1;
                }
                let s2 = r3_host_alloc(
                    cxt,
                    (nruns as usize) * 2048,
                    false,
                    false,
                    &mut wins_raw,
                    &mut eb,
                );
                if s2 != SiftStatus::Ok {
                    return s2;
                }
                let s3 = r3_host_spool_budget(2 * BLCKSZ, &mut pool, &mut eb);
                if s3 != SiftStatus::Ok {
                    return s3;
                }
                let s4 = r3_host_spool_shared_named(
                    (**runs).arena,
                    (**runs).fileset,
                    name,
                    &mut offsets,
                    &mut eb,
                );
                if s4 != SiftStatus::Ok {
                    return s4;
                }
                let ios = ios_raw.cast::<CRunIO>();
                let wins = wins_raw.cast::<u8>();
                for i in 0..(nruns as usize) {
                    let so = open_samples(
                        ios.add(i),
                        wins.add(i * 2048),
                        *runs.add(i),
                        pool,
                        plan,
                        &mut eb,
                    );
                    if so != SiftStatus::Ok {
                        return so;
                    }
                }
                let s5 = r3_host_spool_rewind(pool, &mut eb);
                if s5 != SiftStatus::Ok {
                    return s5;
                }
                let s6 = sift_rs_r3_runs_cuts(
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
                    &mut eb,
                );
                if s6 != SiftStatus::Ok {
                    return s6;
                }
                #[cfg(feature = "testing")]
                let merge_peak = {
                    (*plan).samples = samples;
                    (*plan).comparisons = comparisons;
                    (*plan).live = live;
                    (*plan).copied = r3_host_spool_len(pool);
                    let mp = r3_host_mcxt_allocated(cxt) + size_of::<CSiftTermCut>();
                    r3_host_mem_sample();
                    mp
                };
                for i in 0..(nruns as usize) {
                    let r = *runs.add(i);
                    #[cfg(feature = "testing")]
                    {
                        let bytes = (*r).storage.len - (*r).trailer;
                        let ioi = &*ios.add(i);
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
                    if !(*r).spool.is_null() {
                        runs_run_release(r);
                    }
                }
                r3_host_spool_close(pool);
                let s7 = r3_runs_spool_export(offsets, &raw mut (*plan).starts, &mut eb);
                if s7 != SiftStatus::Ok {
                    return s7;
                }
                if ncuts == 0 {
                    r3_host_spool_delete((**runs).arena, (**runs).fileset, name, (*plan).starts);
                }
                #[cfg(feature = "testing")]
                {
                    (*plan).peak = (*plan)
                        .peak
                        .max(merge_peak + r3_host_spool_resident((*plan).starts))
                        + size_of::<CSiftRunPlan>();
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_write_docs(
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_write_range(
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
                let s1 = sift_rs_r3_runs_open_readers(
                    runs,
                    nruns,
                    budget,
                    &mut positions,
                    &mut ndocs,
                    &mut rd,
                    &mut eb,
                );
                if s1 != SiftStatus::Ok {
                    return s1;
                }
                let s2 = sift_rs_r3_runs_seek_range(rd, nruns, starts, lo, &mut eb);
                if s2 != SiftStatus::Ok {
                    return s2;
                }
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
