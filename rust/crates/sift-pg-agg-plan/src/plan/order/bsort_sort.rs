use super::bsort::{BlockSort, BsEntry, SIFT_PAR_MAX_THREADS, SiftBsRawCmp};
use super::host::sift_apc_bsort_par_run;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_planner::fallible_sort::{fallible_introsort_stoppable, merge_sorted_slices};
use sift_planner::sort_layout::{
    BSORT_LEN_MASK, BSORT_PAR_CHUNK, BSORT_PAR_MIN_ROWS, bsort_log2_depth, bsort_slice_range,
};

#[inline]
unsafe fn raw_entry_cmp(arena: &[u8], cmp: SiftBsRawCmp, arg: *mut c_void, a: &BsEntry, b: &BsEntry) -> i32 {
    let (aoff, alen) = (a.off as usize, (a.len_flags & BSORT_LEN_MASK) as usize);
    let (boff, blen) = (b.off as usize, (b.len_flags & BSORT_LEN_MASK) as usize);
    let (sa, sb) = (&arena[aoff..aoff + alen], &arena[boff..boff + blen]);
    // SAFETY: caller provides a valid `cmp`/`arg` callback pair; `sa` and `sb` are valid slices.
    let c = unsafe { cmp(sa.as_ptr(), alen as u32, a.k0, sb.as_ptr(), blen as u32, b.k0, arg) };
    if c != 0 { c } else { a.off.cmp(&b.off) as i32 }
}

struct BsParSortJob<'a> {
    entries: *mut BsEntry,
    arena: &'a [u8],
    cmp: SiftBsRawCmp,
    arg: *mut c_void,
    nrows: u64,
    nslices: u32,
    depth: i32,
    next_slice: AtomicU32,
    stop: AtomicU32,
}

unsafe extern "C" fn bsort_par_worker(_worker: c_int, ctx: *mut c_void) {
    // SAFETY: `sift_apc_bsort_par_run` passes a live `&BsParSortJob`; each claimed slice is disjoint.
    sift_pg_base::ffi_catch_keep!((), unsafe {
        let job = &*ctx.cast::<BsParSortJob<'_>>();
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
                let sub = crate::guard::opt_slice_mut(job.entries.add(lo as usize), (hi - lo) as usize);
                let _ = fallible_introsort_stoppable(
                    sub,
                    job.depth,
                    &mut |a, b| Ok::<_, SiftError>(raw_entry_cmp(job.arena, job.cmp, job.arg, a, b)),
                    &mut || Ok(job.stop.load(Ordering::Relaxed) != 0),
                );
            }
        }
    })
}

unsafe extern "C" fn bsort_par_stop(ctx: *mut c_void) {
    // SAFETY: `sift_apc_bsort_par_run` passes a live `&BsParSortJob`.
    let job = unsafe { &*ctx.cast::<BsParSortJob<'_>>() };
    job.stop.store(1, Ordering::Relaxed);
}

pub(super) fn bsort_sort_in_memory(s: &mut BlockSort) -> Result<(), SiftError> {
    let nrows = s.entries.len();
    if nrows <= 1 {
        return Ok(());
    }
    let depth = bsort_log2_depth(nrows as u64);
    let pool_ok =
        !s.is_tuple && s.parallel_safe && (nrows as u64) >= BSORT_PAR_MIN_ROWS && crate::hooks::sift_par_pool_usable();
    if pool_ok && let Some(raw_cmp) = s.raw_cmp {
        let mut nt = crate::hooks::sift_par_pool_threads();
        if nt > 1 {
            nt = nt.min(((nrows as u64) / BSORT_PAR_CHUNK) as i32).min(SIFT_PAR_MAX_THREADS as i32);
        }
        let tmp_bytes = nrows.saturating_mul(size_of::<BsEntry>());
        if nt > 1 && s.fits(tmp_bytes as u64) {
            let mut job = BsParSortJob {
                entries: s.entries.as_mut_ptr(),
                arena: &s.arena,
                cmp: raw_cmp,
                arg: s.raw_arg,
                nrows: nrows as u64,
                nslices: nt as u32,
                depth,
                next_slice: AtomicU32::new(0),
                stop: AtomicU32::new(0),
            };
            // SAFETY: `job` outlives all workers (waited in `sift_apc_bsort_par_run`), and `raw_cmp` is parallel-safe.
            unsafe {
                host_result!(sift_apc_bsort_par_run(
                    nt,
                    bsort_par_worker,
                    bsort_par_stop,
                    ptr::addr_of_mut!(job).cast(),
                ))?;
            }
            let mut bounds = [0usize; SIFT_PAR_MAX_THREADS + 1];
            for (t, slot) in bounds.iter_mut().enumerate().take(nt as usize + 1) {
                *slot = ((nrows as u64).saturating_mul(t as u64) / (nt as u64)) as usize;
            }
            let mut src = core::mem::take(&mut s.entries);
            let mut dst = vec![BsEntry::default(); nrows];
            let mut slices = nt as usize;
            while slices > 1 {
                let mut next_slices = 0usize;
                let mut next_bounds = [0usize; SIFT_PAR_MAX_THREADS + 1];
                for p in (0..slices).step_by(2) {
                    let (lo, mid) = (bounds[p], bounds[p + 1]);
                    if p + 1 < slices {
                        let hi = bounds[p + 2];
                        merge_sorted_slices(&src[lo..mid], &src[mid..hi], &mut dst[lo..hi], |a, b| {
                            // SAFETY: `raw_cmp` and `s.raw_arg` were validated at creation.
                            unsafe { raw_entry_cmp(&s.arena, raw_cmp, s.raw_arg, a, b) }
                        });
                        next_slices += 1;
                        next_bounds[next_slices] = hi;
                    } else {
                        dst[lo..mid].copy_from_slice(&src[lo..mid]);
                        next_slices += 1;
                        next_bounds[next_slices] = mid;
                    }
                }
                bounds[..=next_slices].copy_from_slice(&next_bounds[..=next_slices]);
                slices = next_slices;
                core::mem::swap(&mut src, &mut dst);
            }
            s.entries = src;
            let _ = s.memory();
            return Ok(());
        }
    }
    if s.is_tuple {
        // SAFETY: `s.tuple_ctx` is initialized in `s.cx`; `s.arena` and `s.entries` are live and valid.
        return unsafe {
            host_result!(sift_pg_agg_abi::externs::sift_tgv_bsort_tuple_sort(
                s.tuple_ctx.cast(),
                s.arena.as_ptr(),
                s.entries.as_mut_ptr().cast::<c_void>(),
                nrows as u64,
                ptr::addr_of!(s.first_key).cast::<c_void>(),
                &mut s.stats.run_comparisons,
            ))
        };
    }
    let Some(raw_cmp) = s.raw_cmp else {
        return Ok(());
    };
    let (arena, raw_arg) = (&s.arena, s.raw_arg);
    fallible_introsort_stoppable(
        &mut s.entries,
        depth,
        // SAFETY: `raw_cmp` and `raw_arg` were validated at creation.
        &mut |a, b| Ok(unsafe { raw_entry_cmp(arena, raw_cmp, raw_arg, a, b) }),
        &mut || Ok(false),
    )
}
