//! Thin FFI driver for in-memory and parallel introsort in `SiftBlockSort`,
//! backed by `#![forbid(unsafe_code)]` `sift_planner::r3_sort_alg`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::r3_order::{
    BSORT_LEN_MASK, BSORT_PAR_CHUNK, BSORT_PAR_MIN_ROWS, bsort_log2_depth, bsort_slice_range,
};
use sift_planner::r3_sort_alg::{fallible_introsort_stoppable, merge_sorted_slices};

use crate::c_host::sift_host_check_interrupts;

use super::bsort::{
    BsEntry, CSiftBlockSort, SIFT_PAR_MAX_THREADS, SiftBsRawCmp, bsort_alloc_in_cx,
    bsort_compare_rows, bsort_fits, sift_apc_bsort_par_run, sift_apc_bsort_par_threads,
    sift_apc_bsort_par_usable, sift_apc_bsort_pfree,
};
use crate::r3_f1_ws_ffi::scan::check_status;

#[inline]
unsafe fn raw_entry_cmp(
    arena: *const u8,
    cmp: SiftBsRawCmp,
    arg: *mut c_void,
    a: &BsEntry,
    b: &BsEntry,
) -> i32 {
    // SAFETY: `a.off` and `b.off` point into `arena`.
    let c = unsafe {
        cmp(
            arena.add(a.off as usize),
            a.len_flags & BSORT_LEN_MASK,
            a.k0,
            arena.add(b.off as usize),
            b.len_flags & BSORT_LEN_MASK,
            b.k0,
            arg,
        )
    };
    if c != 0 {
        c
    } else if a.off < b.off {
        -1
    } else if a.off > b.off {
        1
    } else {
        0
    }
}

struct BsOrder {
    s: *mut CSiftBlockSort,
    arena: *const u8,
    cmp: Option<SiftBsRawCmp>,
    arg: *mut c_void,
    stop: *const AtomicU32,
    err: *mut SiftErrBuf,
}

impl BsOrder {
    #[inline]
    unsafe fn cmp_entries(&self, a: &BsEntry, b: &BsEntry) -> Result<i32, SiftStatus> {
        if !self.s.is_null() {
            // SAFETY: `self.s` is valid in single-threaded tuple/raw sort mode.
            let sr = unsafe { &mut *self.s };
            // SAFETY: `a.off` and `b.off` are valid arena offsets.
            let c = unsafe {
                bsort_compare_rows(
                    sr,
                    sr.arena.add(a.off as usize),
                    a.len_flags,
                    a.k0,
                    sr.arena.add(b.off as usize),
                    b.len_flags,
                    b.k0,
                    self.err,
                )
            }?;
            sr.stats.run_comparisons += 1;
            if c != 0 {
                return Ok(c);
            }
            return Ok(if a.off < b.off {
                -1
            } else if a.off > b.off {
                1
            } else {
                0
            });
        }
        let Some(cmp) = self.cmp else {
            return Ok(0);
        };
        // SAFETY: pure-C raw comparison on arena entries.
        Ok(unsafe { raw_entry_cmp(self.arena, cmp, self.arg, a, b) })
    }

    #[inline]
    unsafe fn stopped(&self) -> Result<bool, SiftStatus> {
        if !self.s.is_null() {
            // SAFETY: `self.s` and `self.err` are valid; check interrupts periodically to avoid
            // `SIFT_HOST_TRY` (`__sigsetjmp`) on every introsort pivot of tiny group sorts.
            let sr = unsafe { &*self.s };
            if (sr.stats.run_comparisons & 1023) == 0 {
                // SAFETY: `self.err` is valid.
                check_status(unsafe { sift_host_check_interrupts(self.err) })?;
            }
        }
        if !self.stop.is_null() {
            // SAFETY: `self.stop` points to live `AtomicU32`.
            return Ok(unsafe { (*self.stop).load(Ordering::Relaxed) } != 0);
        }
        Ok(false)
    }
}

#[repr(C)]
struct BsParSortJob {
    entries: *mut BsEntry,
    arena: *const u8,
    cmp: Option<SiftBsRawCmp>,
    arg: *mut c_void,
    nrows: u64,
    nslices: u32,
    depth: i32,
    next_slice: AtomicU32,
    stop: AtomicU32,
}

unsafe extern "C" fn bsort_par_worker(_worker: c_int, ctx: *mut c_void) {
    // SAFETY: `ctx` points to live `BsParSortJob` for the duration of the pool run.
    let job = unsafe { &*ctx.cast::<BsParSortJob>() };
    let o = BsOrder {
        s: ptr::null_mut(),
        arena: job.arena,
        cmp: job.cmp,
        arg: job.arg,
        stop: &job.stop,
        err: ptr::null_mut(),
    };
    loop {
        if job.stop.load(Ordering::Relaxed) != 0 {
            return;
        }
        let s = job.next_slice.fetch_add(1, Ordering::Relaxed);
        if s >= job.nslices {
            return;
        }
        let (lo, hi) = bsort_slice_range(job.nrows, s, job.nslices);
        if hi > lo {
            // SAFETY: each worker owns the disjoint subslice `[lo, hi)` of `job.entries`.
            let sub = unsafe {
                slice::from_raw_parts_mut(job.entries.add(lo as usize), (hi - lo) as usize)
            };
            let _ = fallible_introsort_stoppable(
                sub,
                job.depth,
                &mut |a, b| {
                    // SAFETY: entries belong to `job.arena`.
                    unsafe { o.cmp_entries(a, b) }
                },
                &mut || {
                    // SAFETY: reads `job.stop` atomically.
                    unsafe { o.stopped() }
                },
            );
        }
    }
}

unsafe extern "C" fn bsort_par_stop(ctx: *mut c_void) {
    // SAFETY: `ctx` points to live `BsParSortJob`.
    let job = unsafe { &*ctx.cast::<BsParSortJob>() };
    job.stop.store(1, Ordering::Relaxed);
}

pub(super) unsafe fn bsort_sort_in_memory(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if s.nrows <= 1 {
        return Ok(());
    }
    let depth = bsort_log2_depth(s.nrows);
    // SAFETY: checks pool availability.
    let pool_ok = !s.is_tuple
        && s.parallel_safe
        && s.nrows >= BSORT_PAR_MIN_ROWS
        && unsafe { sift_apc_bsort_par_usable() };
    if pool_ok && let Some(raw_cmp) = s.raw_cmp {
        // SAFETY: queries worker thread count.
        let mut nt = unsafe { sift_apc_bsort_par_threads() };
        if nt > 1 {
            let max_t = s.nrows / BSORT_PAR_CHUNK;
            if (nt as u64) > max_t {
                nt = max_t as c_int;
            }
            if (nt as usize) > SIFT_PAR_MAX_THREADS {
                nt = SIFT_PAR_MAX_THREADS as c_int;
            }
        }
        let tmp_bytes = (s.nrows as usize).saturating_mul(size_of::<BsEntry>());
        // SAFETY: checks memory fit.
        if nt > 1 && unsafe { bsort_fits(s, tmp_bytes as u64) } {
            let mut job = BsParSortJob {
                entries: s.entries,
                arena: s.arena,
                cmp: Some(raw_cmp),
                arg: s.raw_arg,
                nrows: s.nrows,
                nslices: nt as u32,
                depth,
                next_slice: AtomicU32::new(0),
                stop: AtomicU32::new(0),
            };
            // SAFETY: runs worker pool inside C `PG_TRY`/`PG_FINALLY` wait guard.
            check_status(unsafe {
                sift_apc_bsort_par_run(
                    nt,
                    bsort_par_worker,
                    bsort_par_stop,
                    ptr::addr_of_mut!(job).cast::<c_void>(),
                    err,
                )
            })?;
            let mut bounds = [0u64; SIFT_PAR_MAX_THREADS + 1];
            for (t, slot) in bounds.iter_mut().enumerate().take(nt as usize + 1) {
                *slot = (s.nrows.saturating_mul(t as u64)) / (nt as u64);
            }
            // SAFETY: allocates temporary merge buffer in `s.cx`.
            let tmp = unsafe { bsort_alloc_in_cx(s, tmp_bytes, false, err) }?.cast::<BsEntry>();
            let nrows = s.nrows as usize;
            let mut src_ptr = s.entries;
            let mut dst_ptr = tmp;
            let mut slices = nt as usize;
            let arena = s.arena;
            let raw_arg = s.raw_arg;
            while slices > 1 {
                // SAFETY: `src_ptr` and `dst_ptr` are disjoint `nrows`-element buffers.
                let (src_s, dst_s) = unsafe {
                    (
                        slice::from_raw_parts(src_ptr, nrows),
                        slice::from_raw_parts_mut(dst_ptr, nrows),
                    )
                };
                let mut next_slices = 0usize;
                let mut next_bounds = [0u64; SIFT_PAR_MAX_THREADS + 1];
                let mut p = 0usize;
                while p < slices {
                    let lo = bounds[p] as usize;
                    let mid = bounds[p + 1] as usize;
                    if p + 1 < slices {
                        let hi = bounds[p + 2] as usize;
                        merge_sorted_slices(
                            &src_s[lo..mid],
                            &src_s[mid..hi],
                            &mut dst_s[lo..hi],
                            |a, b| {
                                // SAFETY: pure-C raw comparison on `arena` entries.
                                unsafe { raw_entry_cmp(arena, raw_cmp, raw_arg, a, b) }
                            },
                        );
                        next_slices += 1;
                        next_bounds[next_slices] = bounds[p + 2];
                    } else {
                        dst_s[lo..mid].copy_from_slice(&src_s[lo..mid]);
                        next_slices += 1;
                        next_bounds[next_slices] = bounds[p + 1];
                    }
                    p += 2;
                }
                bounds[..=next_slices].copy_from_slice(&next_bounds[..=next_slices]);
                slices = next_slices;
                core::mem::swap(&mut src_ptr, &mut dst_ptr);
            }
            // SAFETY: copies final sorted buffer back if needed and frees `tmp`.
            unsafe {
                if src_ptr != s.entries {
                    ptr::copy_nonoverlapping(src_ptr, s.entries, nrows);
                }
                sift_apc_bsort_pfree(tmp.cast::<c_void>());
            }
            return Ok(());
        }
    }
    let entries_ptr = s.entries;
    let nrows = s.nrows as usize;
    let o = BsOrder {
        s: if s.is_tuple { s } else { ptr::null_mut() },
        arena: s.arena,
        cmp: s.raw_cmp,
        arg: s.raw_arg,
        stop: ptr::null(),
        err,
    };
    // SAFETY: `entries_ptr` holds `nrows` writable `BsEntry` elements; `o.cmp_entries` never
    // accesses `s.entries`.
    let arr = unsafe { slice::from_raw_parts_mut(entries_ptr, nrows) };
    fallible_introsort_stoppable(
        arr,
        depth,
        &mut |a, b| {
            // SAFETY: `a` and `b` point into `s.arena`.
            unsafe { o.cmp_entries(a, b) }
        },
        &mut || {
            // SAFETY: checks PG interrupts.
            unsafe { o.stopped() }
        },
    )
}
