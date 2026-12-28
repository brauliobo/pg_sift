use super::bsort::{
    BsEntry, BsortCompareRowsArgs, CSiftBlockSort, SIFT_PAR_MAX_THREADS, SiftBsRawCmp,
    bsort_alloc_in_cx, bsort_compare_rows, bsort_fits, sift_apc_bsort_par_run,
    sift_apc_bsort_pfree,
};
use crate::c::sift_host_check_interrupts;
use crate::hooks::check_status;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, Ordering};
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::fallible_sort::{fallible_introsort_stoppable, merge_sorted_slices};
use sift_planner::sort_layout::{
    BSORT_LEN_MASK, BSORT_PAR_CHUNK, BSORT_PAR_MIN_ROWS, bsort_log2_depth, bsort_slice_range,
};
#[inline]
unsafe fn raw_entry_cmp(
    arena: *const u8,
    cmp: SiftBsRawCmp,
    arg: *mut sift_abi::PgNode,
    a: &BsEntry,
    b: &BsEntry,
) -> i32 {
    let c = unsafe {
        cmp(
            arena.add(a.off as usize),
            a.len_flags & BSORT_LEN_MASK,
            a.k0,
            arena.add(b.off as usize),
            b.len_flags & BSORT_LEN_MASK,
            b.k0,
            arg.cast(),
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
    arg: *mut sift_abi::PgNode,
    stop: *const AtomicU32,
    err: *mut SiftErrBuf,
}
impl BsOrder {
    #[inline]
    unsafe fn cmp_entries(&self, a: &BsEntry, b: &BsEntry) -> Result<i32, SiftStatus> {
        unsafe {
            if !self.s.is_null() {
                let sr = &mut *self.s;
                let arena = sr.arena;
                let c = bsort_compare_rows(BsortCompareRowsArgs {
                    s: sr,
                    a: arena.add(a.off as usize),
                    alen_flags: a.len_flags,
                    ak0: a.k0,
                    b: arena.add(b.off as usize),
                    blen_flags: b.len_flags,
                    bk0: b.k0,
                    err: self.err,
                })?;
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
            Ok(raw_entry_cmp(self.arena, cmp, self.arg, a, b))
        }
    }
    #[inline]
    unsafe fn stopped(&self) -> Result<bool, SiftStatus> {
        unsafe {
            if !self.s.is_null() {
                let sr = &*self.s;
                if (sr.stats.run_comparisons & 1023) == 0 {
                    check_status(sift_host_check_interrupts(self.err))?;
                }
            }
            if !self.stop.is_null() {
                return Ok((*self.stop).load(Ordering::Relaxed) != 0);
            }
            Ok(false)
        }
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
    unsafe {
        let job = &*ctx.cast::<BsParSortJob>();
        let o = BsOrder {
            s: ptr::null_mut(),
            arena: job.arena,
            cmp: job.cmp,
            arg: job.arg.cast(),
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
                let sub =
                    slice::from_raw_parts_mut(job.entries.add(lo as usize), (hi - lo) as usize);
                let _ = fallible_introsort_stoppable(
                    sub,
                    job.depth,
                    &mut |a, b| o.cmp_entries(a, b),
                    &mut || o.stopped(),
                );
            }
        }
    }
}
unsafe extern "C" fn bsort_par_stop(ctx: *mut c_void) {
    let job = unsafe { &*ctx.cast::<BsParSortJob>() };
    job.stop.store(1, Ordering::Relaxed);
}
pub unsafe fn bsort_sort_in_memory(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if s.nrows <= 1 {
            return Ok(());
        }
        let depth = bsort_log2_depth(s.nrows);
        let pool_ok = !s.is_tuple
            && s.parallel_safe
            && s.nrows >= BSORT_PAR_MIN_ROWS
            && crate::hooks::sift_par_pool_usable();
        if pool_ok && let Some(raw_cmp) = s.raw_cmp {
            let mut nt = crate::hooks::sift_par_pool_threads();
            if nt > 1 {
                let max_t = s.nrows / BSORT_PAR_CHUNK;
                if (nt as u64) > max_t {
                    nt = max_t as i32;
                }
                if (nt as usize) > SIFT_PAR_MAX_THREADS {
                    nt = SIFT_PAR_MAX_THREADS as i32;
                }
            }
            let tmp_bytes = (s.nrows as usize).saturating_mul(size_of::<BsEntry>());
            if nt > 1 && bsort_fits(s, tmp_bytes as u64) {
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
                check_status(sift_apc_bsort_par_run(
                    nt,
                    bsort_par_worker,
                    bsort_par_stop,
                    ptr::addr_of_mut!(job).cast(),
                    err,
                ))?;
                let mut bounds = [0u64; SIFT_PAR_MAX_THREADS + 1];
                for (t, slot) in bounds.iter_mut().enumerate().take(nt as usize + 1) {
                    *slot = (s.nrows.saturating_mul(t as u64)) / (nt as u64);
                }
                let tmp = bsort_alloc_in_cx(s, tmp_bytes, false, err)?.cast::<BsEntry>();
                let (nrows, mut src_ptr, mut dst_ptr) = (s.nrows as usize, s.entries, tmp);
                let (mut slices, arena, raw_arg) = (nt as usize, s.arena, s.raw_arg);
                while slices > 1 {
                    let (src_s, dst_s) = (
                        slice::from_raw_parts(src_ptr, nrows),
                        slice::from_raw_parts_mut(dst_ptr, nrows),
                    );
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
                                |a, b| raw_entry_cmp(arena, raw_cmp, raw_arg.cast(), a, b),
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
                if src_ptr != s.entries {
                    ptr::copy_nonoverlapping(src_ptr, s.entries, nrows);
                }
                sift_apc_bsort_pfree(tmp.cast());
                return Ok(());
            }
        }
        if s.is_tuple {
            return check_status(sift_pg_agg_abi::externs::sift_tgv_bsort_tuple_sort(
                s.tuple_ctx.cast(),
                s.arena,
                s.entries.cast::<c_void>(),
                s.nrows,
                ptr::addr_of!(s.first_key).cast::<c_void>(),
                &mut s.stats.run_comparisons,
                err,
            ));
        }
        let (entries_ptr, nrows) = (s.entries, s.nrows as usize);
        let o = BsOrder {
            s: ptr::null_mut(),
            arena: s.arena,
            cmp: s.raw_cmp,
            arg: s.raw_arg.cast(),
            stop: ptr::null(),
            err,
        };
        let arr = slice::from_raw_parts_mut(entries_ptr, nrows);
        fallible_introsort_stoppable(arr, depth, &mut |a, b| o.cmp_entries(a, b), &mut || {
            o.stopped()
        })
    }
}
