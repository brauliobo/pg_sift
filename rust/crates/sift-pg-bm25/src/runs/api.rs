//! Direct C-ABI entrypoints for BM25 sorted runs I/O, readers, batches, and merges
//! (replaces `src/bm25/bridge/runs_host_ext.c`).

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::host::r3_raise_err;

use super::{
    CBatch, CRunIO, CRunReader, CSiftRun, sift_rs_r3_batch_flush, sift_rs_r3_run_finish,
    sift_rs_r3_runs_post_read,
};

#[inline]
unsafe fn raise_if_err(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: no Rust `Drop` values are live on this stack frame; `r3_raise_err` diverges.
        unsafe { r3_raise_err(st, eb) };
    }
}

/// Finishes writing `run` and its trailer (`run_finish`).
///
/// # Safety
/// `run` and `io` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn run_finish(run: *mut CSiftRun, io: *mut CRunIO) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_run_finish(run, io, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// Streams position bytes from `RunReader` (`runs_post_read`).
///
/// # Safety
/// `arg` must be a valid `CRunReader`; `dst` must hold `cap` writable bytes.
pub unsafe extern "C" fn runs_post_read(arg: *mut c_void, dst: *mut u8, cap: usize) -> usize {
    let mut n = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st =
        unsafe { sift_rs_r3_runs_post_read(arg.cast::<CRunReader>(), dst, cap, &mut n, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
    n
}

/// Flushes a posting batch (`batch_flush`).
///
/// # Safety
/// `bt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn batch_flush(bt: *mut CBatch) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides a valid `CBatch`.
    let st = unsafe { sift_rs_r3_batch_flush(bt, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}
