//! Direct C-ABI entrypoints for BM25 sorted runs, cuts, segment read plans,
//! and segment-to-run streaming (replaces `src/bm25/bridge/runs_host.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_bm25_ffi::host::{
    host_in_temp_mcxt, r3_host_alloc, r3_host_mcxt_create, r3_host_mcxt_current,
    r3_host_mcxt_delete, r3_host_mcxt_switch, r3_host_pfree, r3_host_spool_budget,
    r3_host_spool_close,
};
use crate::r3_bm25_ffi::runs::io::io_varint_rs;
use crate::r3_bm25_ffi::runs::{
    CMergeOut, CRunReader, CSiftRun, CSiftSpoolRef, CSiftTermCut, sift_merge_fanin,
    sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_runs_merge_readers,
    sift_rs_r3_runs_open_readers, sift_rs_r3_runs_shrink,
};
use crate::r3_bm25_ffi::seg_abi::{CSiftScoreRef, r3_seg_maint_budget};
use crate::r3_bm25_ffi::seg_api::{
    sift_segw_attrs, sift_segw_begin, sift_segw_captured_attrs, sift_segw_fields, sift_segw_finish,
};
use crate::r3_bm25_ffi::writer::{
    CSiftSegmentWriter, sift_segw_spool, sift_segw_track, sift_segw_use_arena,
};
use crate::tbc_rest_ffi::bm25_runs::{
    sift_rs_merge_term_bytes, sift_rs_run_file_fmt, sift_rs_runs_note_term, sift_rs_seg_postings,
};

/// C-ABI mirror of `RunHome` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunHome {
    pub fileset: *mut c_void,
    pub arena: *mut c_void,
    pub worker: c_int,
    pub nfiles: c_int,
    pub resident_budget: usize,
    pub resident_used: usize,
    pub merge_done: u64,
    pub merge_total: u64,
    pub progress: Option<unsafe extern "C" fn(u64, u64)>,
}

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

use crate::r3_bm25_ffi::host_ops::eval_ops::r3_runs_report_progress;
use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_attr_src_try, r3_host_seg_postings_knob, r3_host_spool_arena_free,
    r3_host_spool_limit_resident, r3_host_spool_open,
};
pub(super) use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_spool_delete, r3_host_spool_resident, r3_host_spool_shared_named,
    r3_host_spool_spilled, r3_runs_spool_export,
};
use crate::r3_bm25_ffi::host_ops::r3_host_chunk_mcxt;
#[cfg(feature = "testing")]
pub(super) use crate::r3_bm25_ffi::host_ops::r3_host_mcxt_allocated;

#[inline]
pub(super) fn merge_reader_bytes(budget: usize) -> usize {
    (budget / 3).max(1)
}

#[inline]
pub(super) fn merge_writer_bytes(budget: usize) -> usize {
    budget.saturating_sub(merge_reader_bytes(budget))
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_run_note_term(
    run: *mut CSiftRun,
    len: c_int,
    df: u64,
    posbytes: u64,
) {
    // SAFETY: `run` is valid.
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_seg_postings(budget: usize) -> u64 {
    // SAFETY: reads test knob.
    let knob = unsafe { r3_host_seg_postings_knob() };
    sift_rs_seg_postings(budget, knob)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_merge_term_bytes(budget: usize) -> usize {
    // SAFETY: reads test knob.
    let knob = unsafe { r3_host_seg_postings_knob() };
    sift_rs_merge_term_bytes(budget, knob)
}

std::thread_local! {
    static RUN_FILE_BUF: core::cell::RefCell<[u8; 32]> = const { core::cell::RefCell::new([0u8; 32]) };
}

fn fmt_run_file_stack(worker: c_int, run: c_int) -> [u8; 32] {
    let mut buf = [0u8; 32];
    // SAFETY: writes NUL-terminated ASCII name into `buf`.
    unsafe { sift_rs_run_file_fmt(worker, run, buf.as_mut_ptr().cast(), buf.len()) };
    buf
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_run_file(worker: c_int, run: c_int) -> *const c_char {
    RUN_FILE_BUF.with(|cell| {
        let mut b = cell.borrow_mut();
        // SAFETY: writes NUL-terminated ASCII name into thread-local buffer.
        unsafe { sift_rs_run_file_fmt(worker, run, b.as_mut_ptr().cast(), b.len()) };
        b.as_ptr().cast::<c_char>()
    })
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn run_new(
    mcxt: *mut c_void,
    fileset: *mut c_void,
    arena: *mut c_void,
    worker: c_int,
    id: c_int,
    nfields: c_int,
) -> *mut CSiftRun {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let total = size_of::<CSiftRun>() + (nfields.max(0) as usize) * size_of::<u64>();
    // SAFETY: allocates zeroed `CSiftRun` with flexible `sum_fdl` array in `mcxt`.
    let st = unsafe { r3_host_alloc(mcxt, total, true, false, &mut raw, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let run = raw.cast::<CSiftRun>();
    // SAFETY: `run` is freshly allocated.
    unsafe {
        (*run).nfields = nfields;
        (*run).resident_limit = usize::MAX;
        (*run).fileset = fileset;
        (*run).arena = arena;
        (*run).worker = worker;
        (*run).id = id;
    }
    run
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn run_new_home(
    mcxt: *mut c_void,
    home: *mut CRunHome,
    fields: c_int,
) -> *mut CSiftRun {
    // SAFETY: allocates run using `home`'s fileset/arena and increments `home->nfiles`.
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
            (*run).resident_limit = reserved.max(r3_host_spool_arena_free((*home).arena));
        }
        run
    }
}

pub(crate) unsafe fn run_open_write_status(
    run: *mut CSiftRun,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: opens shared named spool or zero-budget private spool.
    unsafe {
        let mut sp: *mut c_void = ptr::null_mut();
        if !(*run).fileset.is_null() {
            let name = fmt_run_file_stack((*run).worker, (*run).id);
            let st = r3_host_spool_shared_named(
                (*run).arena,
                (*run).fileset,
                name.as_ptr().cast(),
                &mut sp,
                eb,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            r3_host_spool_limit_resident(sp, (*run).resident_limit);
        } else {
            let old = r3_host_mcxt_switch(r3_host_chunk_mcxt(run.cast()));
            let st = r3_host_spool_budget(0, &mut sp, eb);
            r3_host_mcxt_switch(old);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        (*run).spool = sp;
        *out = sp;
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn run_open_write(run: *mut CSiftRun) -> *mut c_void {
    let mut sp: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { run_open_write_status(run, &mut sp, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    sp
}

pub(crate) unsafe fn run_open_read_status(
    run: *mut CSiftRun,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: opens existing run spool if not already open.
    unsafe {
        if (*run).spool.is_null() {
            let name = fmt_run_file_stack((*run).worker, (*run).id);
            let st = r3_host_spool_open(
                (*run).arena,
                (*run).fileset,
                name.as_ptr().cast(),
                (*run).storage,
                &raw mut (*run).spool,
                eb,
            );
            if st != SiftStatus::Ok {
                return st;
            }
        }
        *out = (*run).spool;
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_run_open(run: *mut CSiftRun) -> *mut c_void {
    let mut sp: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { run_open_read_status(run, &mut sp, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    sp
}

unsafe fn run_close_local(run: *mut CSiftRun) {
    // SAFETY: closes spool and deletes shared fileset entry if any.
    unsafe {
        if !(*run).spool.is_null() {
            r3_host_spool_close((*run).spool);
        }
        if !(*run).fileset.is_null() {
            let name = fmt_run_file_stack((*run).worker, (*run).id);
            r3_host_spool_delete(
                (*run).arena,
                (*run).fileset,
                name.as_ptr().cast(),
                (*run).storage,
            );
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_run_release(run: *mut CSiftRun) {
    // SAFETY: closes run's spool handle without deleting fileset backing.
    unsafe {
        r3_host_spool_close((*run).spool);
        (*run).spool = ptr::null_mut();
    }
}

unsafe fn merge_to_run_status(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    home: *mut CRunHome,
    out_run: *mut *mut CSiftRun,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: merges `runs[..nruns]` into a single new `CSiftRun`.
    unsafe {
        let out = run_new_home(r3_host_mcxt_current(), home, (**runs).nfields);
        let mut cxt: *mut c_void = ptr::null_mut();
        let st0 = r3_host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift run merge".as_ptr(),
            true,
            &mut cxt,
            eb,
        );
        if st0 != SiftStatus::Ok {
            return st0;
        }
        let old = r3_host_mcxt_switch(cxt);
        let res = (|| -> SiftStatus {
            let mut mo = MaybeUninit::<CMergeOut>::zeroed().assume_init();
            mo.run = out;
            mo.home = home.cast();
            let mut positions = false;
            let mut rd: *mut CRunReader = ptr::null_mut();
            let st1 = sift_rs_r3_io_init_write(&raw mut mo.io, out, budget, eb);
            if st1 != SiftStatus::Ok {
                return st1;
            }
            let st2 = sift_rs_r3_runs_open_readers(
                runs,
                nruns,
                budget,
                &mut positions,
                &raw mut (*out).ndocs,
                &mut rd,
                eb,
            );
            if st2 != SiftStatus::Ok {
                return st2;
            }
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
            let st3 = sift_rs_r3_runs_merge_readers(rd, nruns, positions, &mut mo, eb);
            if st3 != SiftStatus::Ok {
                return st3;
            }
            (*home).merge_done += (*out).ndocs;
            if let Some(cb) = (*home).progress
                && (*home).merge_total > 0
            {
                let stp = r3_runs_report_progress(
                    cb,
                    (*home).merge_done.min((*home).merge_total),
                    (*home).merge_total,
                    eb,
                );
                if stp != SiftStatus::Ok {
                    return stp;
                }
            }
            let st4 = sift_rs_r3_run_finish(out, &raw mut mo.io, eb);
            if st4 != SiftStatus::Ok {
                return st4;
            }
            let nf = (*rd).nf as usize;
            let out_fdl = out.add(1).cast::<u64>();
            for i in 0..(nruns as usize) {
                let r = *runs.add(i);
                (*out).sum_dl += (*r).sum_dl;
                let r_fdl = r.add(1).cast::<u64>();
                for f in 0..nf {
                    *out_fdl.add(f) += *r_fdl.add(f);
                }
                if (*home).resident_budget != 0 && (*r).worker == (*home).worker {
                    (*home).resident_used = (*home)
                        .resident_used
                        .saturating_sub(r3_host_spool_resident((*r).storage));
                }
                run_close_local(r);
                r3_host_pfree(r.cast());
            }
            if (*home).resident_budget != 0 {
                (*home).resident_used += r3_host_spool_resident((*out).storage);
            }
            SiftStatus::Ok
        })();
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cxt);
        if res == SiftStatus::Ok {
            *out_run = out;
        }
        res
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_to_run(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    home: *mut CRunHome,
) -> *mut CSiftRun {
    let mut out: *mut CSiftRun = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { merge_to_run_status(runs, nruns, budget, home, &mut out, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    out
}

struct ShrinkCtx {
    budget: usize,
    home: *mut CRunHome,
}

unsafe extern "C" fn shrink_merge_cb(
    arg: *mut c_void,
    sel: *mut *mut CSiftRun,
    n: c_int,
    out: *mut *mut CSiftRun,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = arg.cast::<ShrinkCtx>();
    // SAFETY: delegates directly to Rust `merge_to_run_status`.
    unsafe { merge_to_run_status(sel, n, (*sc).budget, (*sc).home, out, eb) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shrink_work(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    target: c_int,
    budget: usize,
) -> u64 {
    if nruns <= target {
        return 0;
    }
    let mut docs_raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: gathers run doc counts and delegates to Rust shrink-work estimator.
    unsafe {
        check_r3(
            r3_host_alloc(
                r3_host_mcxt_current(),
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
        let work = crate::tbc_rest_ffi::bm25_runs::sift_rs_shrink_work_docs(
            docs,
            nruns,
            target,
            sift_merge_fanin(budget),
        );
        r3_host_pfree(docs_raw);
        work
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shrink_runs(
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
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: shrinks run count down to `target` via Rust shrink driver.
    let st = unsafe {
        sift_rs_r3_runs_shrink(
            runs,
            nruns,
            target,
            sift_merge_fanin(budget),
            (&raw mut sc).cast(),
            shrink_merge_cb,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    target
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_segw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
    positions: bool,
    nfields: c_int,
    attr_layout: u16,
    budget: usize,
    arena: *mut c_void,
) -> *mut CSiftSegmentWriter {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: opens segment writer and configures arena, attrs, and fields.
    unsafe {
        let sw = sift_segw_begin(wt, seg_gen, ref_p, mcxt, positions, budget);
        let mut attr_src: *mut c_void = ptr::null_mut();
        if attr_layout == 0 {
            check_r3(r3_host_attr_src_try(wt, mcxt, &mut attr_src, &mut eb), &eb);
        }
        sift_segw_use_arena(sw, arena);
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
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    mcxt: *mut c_void,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> (SiftStatus, *mut CRunReader, bool, CMergeOut) {
    // SAFETY: opens run readers and initializes segment writer for merge.
    unsafe {
        let mut positions = false;
        let mut ndocs: u64 = 0;
        let mut rd: *mut CRunReader = ptr::null_mut();
        let mut mo = MaybeUninit::<CMergeOut>::zeroed().assume_init();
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
        let sw = runs_segw_begin(
            wt,
            seg_gen,
            ref_p,
            mcxt,
            positions,
            (*rd).nf,
            (*rd).attr_layout,
            budget,
            (**runs).arena,
        );
        mo.budget = budget;
        mo.sw = sw.cast();
        sift_segw_track(sw, progress, arg);
        (SiftStatus::Ok, rd, positions, mo)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_write_tracked(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: merges runs directly into a new segment inside a temporary context.
    let st = unsafe {
        host_in_temp_mcxt(c"sift run merge", true, |cxt, _e| {
            let (st1, rd, positions, mut mo) = runs_open_and_begin(
                runs, nruns, budget, wt, seg_gen, ref_p, cxt, progress, arg, &mut eb,
            );
            if st1 != SiftStatus::Ok {
                return st1;
            }
            sift_segw_spool(mo.sw.cast(), sift_merge_term_bytes(budget));
            let st2 = sift_rs_r3_runs_merge_readers(rd, nruns, positions, &mut mo, &mut eb);
            if st2 != SiftStatus::Ok {
                return st2;
            }
            sift_segw_finish(mo.sw.cast(), entry);
            for i in 0..(nruns as usize) {
                run_close_local(*runs.add(i));
            }
            SiftStatus::Ok
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_write(
    runs: *mut *mut CSiftRun,
    mut nruns: c_int,
    wt: *mut c_void,
    seg_gen: u64,
    ref_p: *const CSiftScoreRef,
    entry: *mut SiftSegEntry,
) {
    // SAFETY: shrinks runs to fanin and writes segment.
    unsafe {
        let mut tmp = MaybeUninit::<CRunHome>::zeroed().assume_init();
        let budget = r3_seg_maint_budget();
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

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_close(runs: *mut *mut CSiftRun, nruns: c_int) {
    // SAFETY: closes every run.
    unsafe {
        for i in 0..(nruns as usize) {
            run_close_local(*runs.add(i));
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_runs_splittable(runs: *mut *mut CSiftRun, nruns: c_int) -> bool {
    // SAFETY: checks trailer and fileset on every run.
    unsafe {
        for i in 0..(nruns as usize) {
            let r = *runs.add(i);
            if (*r).trailer == 0 || (*r).fileset.is_null() {
                return false;
            }
        }
    }
    true
}
