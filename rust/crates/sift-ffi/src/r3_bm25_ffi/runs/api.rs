//! Direct C-ABI entrypoints for BM25 sorted runs I/O, readers, batches, and merges
//! (replaces `src/bm25/bridge/runs_host_ext.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::r3_raise_err;

use super::{
    CBatch, CMergeOut, CRunIO, CRunReader, CSiftRun, CSiftTermCut, sift_rs_r3_batch_flush,
    sift_rs_r3_batch_put, sift_rs_r3_io_flush, sift_rs_r3_io_init_write, sift_rs_r3_io_seek_phys,
    sift_rs_r3_io_write, sift_rs_r3_run_finish, sift_rs_r3_run_sample, sift_rs_r3_runs_merge_docs,
    sift_rs_r3_runs_merge_readers, sift_rs_r3_runs_merge_terms, sift_rs_r3_runs_open_readers,
    sift_rs_r3_runs_post_next, sift_rs_r3_runs_post_read, sift_rs_r3_runs_reader_next_term,
};

#[inline]
unsafe fn raise_if_err(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: no Rust `Drop` values are live on this stack frame; `r3_raise_err` diverges.
        unsafe { r3_raise_err(st, eb) };
    }
}

/// Initializes a `RunIO` for writing a sorted run (`io_init_write`).
///
/// # Safety
/// `io` and `run` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn io_init_write(io: *mut CRunIO, run: *mut CSiftRun, budget: usize) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers; errors raised after Rust frame unwinds.
    let st = unsafe { sift_rs_r3_io_init_write(io, run, budget, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// Writes `bytes` from `src` to `io` (`io_write`).
///
/// # Safety
/// `io` must be valid and `src` readable for `bytes` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn io_write(io: *mut CRunIO, src: *const c_void, bytes: usize) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_io_write(io, src.cast::<u8>(), bytes, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// Flushes buffered bytes in `io` (`io_flush`).
///
/// # Safety
/// `io` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn io_flush(io: *mut CRunIO) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides a valid `CRunIO`.
    let st = unsafe { sift_rs_r3_io_flush(io, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// Seeks `io` to physical offset `phys_off` (`io_seek_phys`).
///
/// # Safety
/// `io` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn io_seek_phys(io: *mut CRunIO, phys_off: u64) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides a valid `CRunIO`.
    let st = unsafe { sift_rs_r3_io_seek_phys(io, phys_off, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// Records a term sample in `io` (`run_sample`).
///
/// # Safety
/// `io` and `term[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn run_sample(io: *mut CRunIO, term: *const c_char, len: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_run_sample(io, term.cast::<u8>(), len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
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

/// Advances `rd` to the next term (`runs_reader_next_term`).
///
/// # Safety
/// `rd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_reader_next_term(rd: *mut CRunReader) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides a valid `CRunReader`.
    let st = unsafe { sift_rs_r3_runs_reader_next_term(rd, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// Streams position bytes from `RunReader` (`runs_post_read`).
///
/// # Safety
/// `arg` must be a valid `CRunReader`; `dst` must hold `cap` writable bytes.
#[unsafe(no_mangle)]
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

/// Advances `rd` to the next posting of the current term (`runs_post_next`).
///
/// # Safety
/// `rd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_post_next(rd: *mut CRunReader) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides a valid `CRunReader`.
    let st = unsafe { sift_rs_r3_runs_post_next(rd, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
    ok
}

/// Opens `nruns` run readers (`runs_open_readers`).
///
/// # Safety
/// `runs[..nruns]`, `positions`, and `ndocs` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_open_readers(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    budget: usize,
    positions: *mut bool,
    ndocs: *mut u64,
) -> *mut CRunReader {
    let mut rd: *mut CRunReader = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe {
        sift_rs_r3_runs_open_readers(runs, nruns, budget, positions, ndocs, &mut rd, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
    rd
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

/// Appends one posting to `bt` (`batch_put`).
///
/// # Safety
/// `bt` must be valid; `rec` must hold `len` bytes if `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn batch_put(
    bt: *mut CBatch,
    key: u64,
    tf: u8,
    dl: u16,
    rec: *const u8,
    len: u32,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_batch_put(bt, key, tf, dl, rec, len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// K-way merges document headers across `rd[..nruns]` (`runs_merge_docs`).
///
/// # Safety
/// `mo` and `rd[..nruns]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_merge_docs(mo: *mut CMergeOut, rd: *mut CRunReader, nruns: c_int) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_runs_merge_docs(mo, rd, nruns, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// K-way merges terms and postings up to `hi` (`runs_merge_terms`).
///
/// # Safety
/// `rd[..nruns]`, `mo`, and optional `hi` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_merge_terms(
    rd: *mut CRunReader,
    nruns: c_int,
    positions: bool,
    mo: *mut CMergeOut,
    hi: *const CSiftTermCut,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_runs_merge_terms(rd, nruns, positions, mo, hi, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}

/// K-way merges documents, terms, and postings (`runs_merge_readers`).
///
/// # Safety
/// `rd[..nruns]` and `mo` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_merge_readers(
    rd: *mut CRunReader,
    nruns: c_int,
    positions: bool,
    mo: *mut CMergeOut,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe { sift_rs_r3_runs_merge_readers(rd, nruns, positions, mo, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_if_err(st, &eb) };
}
