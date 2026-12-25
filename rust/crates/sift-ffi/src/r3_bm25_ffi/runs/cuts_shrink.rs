//! Portable Rust shims for `src/bm25/bridge/runs_host.c`: run shrinking,
//! k-way sample-stream cut selection, range reader seeking, segment sample
//! volumes, and run-dump delta-varint encoding.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::runs_ops::{
    SampleHead, SampleStreamHost, compute_runs_cuts, encode_dump_docs, encode_dump_postings,
    encode_dump_term, plan_shrink_runs,
};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_spool_write};

#[inline]
fn try_cb(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = f(&mut eb);
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(())
}

use super::io::{io_byte_rs, io_get_varint_rs, io_put_rs, io_seek_phys_rs};
use super::reader::{post_next_rs, reader_next_term_rs};
use super::{CRunIO, CRunReader, CSiftRun, CSiftTermCut, SIFT_MAX_TERM_BYTES};

/// Shrinks `runs[..nruns]` down to `target` using deterministic min-heap planning
/// (`sift_shrink_runs` in `src/bm25/bridge/runs_host.c`).
///
/// # Safety
/// `runs[..nruns]` must hold valid `SiftRun*` pointers; `merge_cb` must wrap C merge in `BM25_TRY_RET`.
pub unsafe extern "C" fn sift_rs_r3_runs_shrink(
    runs: *mut *mut CSiftRun,
    nruns: c_int,
    target: c_int,
    fanin: c_int,
    ctx: *mut c_void,
    merge_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut *mut CSiftRun,
        c_int,
        *mut *mut CSiftRun,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nruns.max(0) as usize;
        let tgt = target.max(0) as usize;
        if n <= tgt || tgt == 0 {
            return Ok(());
        }
        // SAFETY: `runs[..n]` holds valid `SiftRun*` pointers.
        let rslice = unsafe { opt_slice_mut(runs, n) };
        let mut slots: Vec<*mut CSiftRun> = rslice.to_vec();
        let docs: Vec<u64> = slots
            .iter()
            .map(|&p| {
                // SAFETY: each slot is a non-null `SiftRun*`.
                unsafe { (*p).ndocs }
            })
            .collect();
        let (steps, final_order) = plan_shrink_runs(&docs, tgt, fanin.max(2) as usize);
        let mut selected: Vec<*mut CSiftRun> = Vec::with_capacity(fanin.max(2) as usize);
        for step in steps {
            selected.clear();
            for idx in step.inputs {
                selected.push(slots[idx]);
            }
            let mut merged: *mut CSiftRun = core::ptr::null_mut();
            // SAFETY: `merge_cb` is a `BM25_TRY_RET` wrapper around `sift_merge_to_run`.
            try_cb(|eb| unsafe {
                merge_cb(
                    ctx,
                    selected.as_mut_ptr(),
                    selected.len() as c_int,
                    &mut merged,
                    eb,
                )
            })?;
            slots[step.dst] = merged;
        }
        for (i, idx) in final_order.into_iter().enumerate() {
            rslice[i] = slots[idx];
        }
        Ok(())
    })
}

struct RunSamplesAdapter<'a> {
    ios: &'a mut [CRunIO],
    left: Vec<u64>,
    offsets_spool: *mut c_void,
}

impl RunSamplesAdapter<'_> {
    fn read_one(&mut self, ri: usize) -> Result<Option<SampleHead>, SiftError> {
        if self.left[ri] == 0 {
            return Ok(None);
        }
        self.left[ri] -= 1;
        let io = &mut self.ios[ri];
        io.nsmp += 1;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `io` is an initialized sample `RunIO`.
        let tlen = unsafe { io_get_varint_rs(io, &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))? as usize;
        if tlen == 0 || tlen > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::Invariant {
                msg: "sift: invalid build run sample length".to_owned(),
            });
        }
        let mut term = Vec::with_capacity(tlen);
        for _ in 0..tlen {
            // SAFETY: `io` is valid.
            let b = unsafe { io_byte_rs(io, &mut eb) }
                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
            term.push(b);
        }
        // SAFETY: `io` is valid.
        let physical = unsafe { io_get_varint_rs(io, &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        // SAFETY: `io` is valid.
        let logical = unsafe { io_get_varint_rs(io, &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        Ok(Some(SampleHead {
            term,
            physical,
            logical,
        }))
    }
}

impl SampleStreamHost for RunSamplesAdapter<'_> {
    fn init_run(&mut self, run_idx: usize) -> Result<(u64, u64, Option<SampleHead>), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `self.ios[run_idx]` is initialized by caller.
        let left = unsafe { io_get_varint_rs(&mut self.ios[run_idx], &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        // SAFETY: `self.ios[run_idx]` is initialized by caller.
        let end = unsafe { io_get_varint_rs(&mut self.ios[run_idx], &mut eb) }
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        self.left[run_idx] = left;
        let first = self.read_one(run_idx)?;
        Ok((left, end, first))
    }

    fn next_sample(&mut self, run_idx: usize) -> Result<Option<SampleHead>, SiftError> {
        self.read_one(run_idx)
    }

    fn emit_starts(&mut self, starts: &[u64]) -> Result<(), SiftError> {
        // SAFETY: `self.offsets_spool` is a valid `SiftSpool`; `starts` bytes are readable.
        try_cb(|eb| unsafe {
            r3_host_spool_write(
                self.offsets_spool,
                starts.as_ptr().cast(),
                core::mem::size_of_val(starts),
                eb,
            )
        })
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        check_interrupts(&mut eb).map_err(|st| SiftError::from_err_buf(st, &eb))
    }
}

/// K-way merges run sample streams to pick byte-balanced cuts (`sift_runs_cuts`).
///
/// # Safety
/// `ios[..nruns]` must be initialized sample `RunIO`s; `offsets_spool` a valid `SiftSpool`;
/// `cuts_out` must hold at least `target` `CSiftTermCut`s; out pointers and `err` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_runs_cuts(
    ios: *mut CRunIO,
    nruns: c_int,
    min_bytes: u64,
    target: c_int,
    offsets_spool: *mut c_void,
    cuts_out: *mut CSiftTermCut,
    ncuts_out: *mut c_int,
    samples_out: *mut u64,
    comparisons_out: *mut u64,
    live_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nruns.max(0) as usize;
        let tgt = target.max(0) as usize;
        // SAFETY: caller provides `n` valid `CRunIO` entries.
        let io_slice = unsafe { opt_slice_mut(ios, n) };
        let mut adapter = RunSamplesAdapter {
            ios: io_slice,
            left: vec![0u64; n],
            offsets_spool,
        };
        let res = compute_runs_cuts(&mut adapter, n, min_bytes, tgt)?;
        // SAFETY: `cuts_out` has room for at least `res.cuts.len()` entries (`<= tgt`).
        let dst = unsafe { opt_slice_mut(cuts_out, res.cuts.len()) };
        for (slot, term) in dst.iter_mut().zip(&res.cuts) {
            let len = term.len().min(SIFT_MAX_TERM_BYTES);
            slot.len = len as c_int;
            slot.term[..len].copy_from_slice(&term[..len]);
        }
        // SAFETY: output pointers are writable when non-null.
        unsafe {
            if !ncuts_out.is_null() {
                *ncuts_out = res.cuts.len() as c_int;
            }
            if !samples_out.is_null() {
                *samples_out = res.total_samples;
            }
            if !comparisons_out.is_null() {
                *comparisons_out = res.comparisons;
            }
            if !live_out.is_null() {
                *live_out = res.live_cursors;
            }
        }
        Ok(())
    })
}

/// Seeks each run reader to `starts[i]` and skips terms strictly before `lo` (`sift_runs_write_range`).
///
/// # Safety
/// `rd[..nruns]` and `starts[..nruns]` must be valid; `lo` may be null.
pub unsafe extern "C" fn sift_rs_r3_runs_seek_range(
    rd: *mut CRunReader,
    nruns: c_int,
    starts: *const u64,
    lo: *const CSiftTermCut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nruns.max(0) as usize;
        // SAFETY: caller provides `n` valid readers and `starts`.
        let (readers, st_slice) = unsafe { (opt_slice_mut(rd, n), opt_slice(starts, n)) };
        // SAFETY: `lo` is null or a valid `CSiftTermCut`.
        let lo_term = unsafe { lo.as_ref() }
            .map(|c| &c.term[..(c.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES)]);
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..n {
            if st_slice[i] == 0 {
                continue;
            }
            let r = &mut readers[i];
            // SAFETY: `r.io` is a valid `RunIO`.
            unsafe { io_seek_phys_rs(&mut r.io, st_slice[i], &mut eb) }
                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
            // SAFETY: `r` is a valid `RunReader`.
            unsafe { reader_next_term_rs(r, &mut eb) }
                .map_err(|st| SiftError::from_err_buf(st, &eb))?;
            if let Some(lo_bytes) = lo_term {
                while r.len > 0 && &r.term[..(r.len as usize).min(SIFT_MAX_TERM_BYTES)] < lo_bytes {
                    r.pleft = r.df;
                    r.pkey = 0;
                    loop {
                        // SAFETY: `r` is a valid `RunReader`.
                        let more = unsafe { post_next_rs(r, &mut eb) }
                            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
                        if !more {
                            break;
                        }
                    }
                    // SAFETY: `r` is a valid `RunReader`.
                    unsafe { reader_next_term_rs(r, &mut eb) }
                        .map_err(|st| SiftError::from_err_buf(st, &eb))?;
                }
            }
        }
        Ok(())
    })
}

fn put_encoded_to_io(io: *mut CRunIO, bytes: &[u8]) -> Result<(), SiftError> {
    if bytes.is_empty() {
        return Ok(());
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `io` is a valid writable `RunIO` and `bytes` is readable.
    unsafe { io_put_rs(&mut *io, bytes.as_ptr(), bytes.len(), &mut eb) }
        .map_err(|st| SiftError::from_err_buf(st, &eb))
}

/// Delta-varint encodes a doc batch into `io` (`dump_docs`).
///
/// # Safety
/// `io`, `prev_io`, `keys[..n]`, `dl[..n]`, `fdl[..n*nf]`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_dump_docs(
    io: *mut CRunIO,
    prev_io: *mut u64,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    nf: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let count = n.max(0) as usize;
        let fields = nf.max(0) as usize;
        // SAFETY: caller provides valid slices and mutable `prev_io`.
        let (ks, dls, fdls, prev) = unsafe {
            (
                opt_slice(keys, count),
                opt_slice(dl, count),
                opt_slice(fdl, count * fields),
                &mut *prev_io,
            )
        };
        let mut buf = Vec::with_capacity(count * (12 + fields * 3));
        encode_dump_docs(prev, ks, dls, fdls, fields, &mut buf);
        put_encoded_to_io(io, &buf)
    })
}

/// Encodes one term header into `io` (`dump_term`).
///
/// # Safety
/// `io`, `term[..len]`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_r3_dump_term(
    io: *mut CRunIO,
    term: *const u8,
    len: c_int,
    df: u64,
    haspos: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `term[..len]` is readable.
        let t = unsafe { opt_slice(term, len.max(0) as usize) };
        let mut buf = Vec::with_capacity(t.len() + 24);
        encode_dump_term(t, df, haspos, &mut buf);
        put_encoded_to_io(io, &buf)
    })
}

/// Delta-varint encodes a posting batch into `io` (`dump_postings`).
///
/// # Safety
/// `io`, `prev_io`, `keys[..n]`, `tf[..n]`, `dl[..n]`, `poslen[..n]` (and `pos` if non-null), and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_dump_postings(
    io: *mut CRunIO,
    prev_io: *mut u64,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    pos: *const u8,
    poslen: *const u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let count = n.max(0) as usize;
        // SAFETY: caller provides valid arrays and mutable `prev_io`.
        let prev = unsafe { &mut *prev_io };
        // SAFETY: caller provides `count` readable keys, tfs, and dls.
        let ks = unsafe { opt_slice(keys, count) };
        // SAFETY: caller provides `count` readable tfs.
        let tfs = unsafe { opt_slice(tf, count) };
        // SAFETY: caller provides `count` readable dls.
        let dls = unsafe { opt_slice(dl, count) };
        let (pos_opt, plens) = if !pos.is_null() {
            // SAFETY: `poslen[..count]` is readable when `pos` is non-null.
            let pl = unsafe { opt_slice(poslen, count) };
            let total_pos: usize = pl.iter().map(|&x| x as usize).sum();
            // SAFETY: `pos` holds `total_pos` readable bytes.
            let pb = unsafe { opt_slice(pos, total_pos) };
            (Some(pb), pl)
        } else {
            (None, &[][..])
        };
        let mut buf = Vec::with_capacity(count * 16 + pos_opt.map_or(0, <[u8]>::len));
        encode_dump_postings(prev, ks, tfs, dls, pos_opt, plens, &mut buf);
        put_encoded_to_io(io, &buf)
    })
}
