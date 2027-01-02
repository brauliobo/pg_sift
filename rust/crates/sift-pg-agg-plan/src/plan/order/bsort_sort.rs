use super::bsort::{BlockSort, BsEntry, SIFT_PAR_MAX_THREADS, SortMode};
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

struct BsParSortJob<'a> {
    entries: *mut BsEntry,
    compare: &'a dyn Fn(&BsEntry, &BsEntry) -> i32,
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
                let sub = &mut crate::guard::opt_slice_mut(job.entries, hi as usize)[lo as usize..hi as usize];
                let _ = fallible_introsort_stoppable(
                    sub,
                    job.depth,
                    &mut |a, b| Ok::<_, SiftError>((job.compare)(a, b)),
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
    unsafe {
        let nrows = s.entries.len();
        if nrows <= 1 {
            return Ok(());
        }
        let depth = bsort_log2_depth(nrows as u64);
        if let SortMode::Tuple { ctx, ref key } = s.mode {
            return {
                host_result!(sift_pg_agg_abi::externs::sift_tgv_bsort_tuple_sort(
                    ctx.cast(),
                    s.arena.as_ptr(),
                    s.entries.as_mut_ptr().cast::<c_void>(),
                    nrows as u64,
                    ptr::from_ref(key).cast::<c_void>(),
                    &mut s.stats.run_comparisons,
                ))
            };
        }
        let SortMode::Raw { cmp: Some(cmp), arg, parallel_safe } = s.mode else {
            return Ok(());
        };

        let nt = if parallel_safe && (nrows as u64) >= BSORT_PAR_MIN_ROWS && crate::hooks::sift_par_pool_usable() {
            let mut nt = crate::hooks::sift_par_pool_threads();
            if nt > 1 {
                nt = nt.min(((nrows as u64) / BSORT_PAR_CHUNK) as i32).min(SIFT_PAR_MAX_THREADS as i32);
            }
            nt
        } else {
            1
        };
        let parallel = nt > 1 && s.fits(nrows.saturating_mul(size_of::<BsEntry>()) as u64);
        let arena = &s.arena;
        let compare = |a: &BsEntry, b: &BsEntry| {
            let (aoff, alen) = (a.off as usize, (a.len_flags & BSORT_LEN_MASK) as usize);
            let (boff, blen) = (b.off as usize, (b.len_flags & BSORT_LEN_MASK) as usize);
            let (sa, sb) = (&arena[aoff..aoff + alen], &arena[boff..boff + blen]);
            let c = cmp(sa.as_ptr(), alen as u32, a.k0, sb.as_ptr(), blen as u32, b.k0, arg);
            if c != 0 { c } else { a.off.cmp(&b.off) as i32 }
        };

        if parallel {
            let mut job = BsParSortJob {
                entries: s.entries.as_mut_ptr(),
                compare: &compare,
                nrows: nrows as u64,
                nslices: nt as u32,
                depth,
                next_slice: AtomicU32::new(0),
                stop: AtomicU32::new(0),
            };
            host_result!(sift_apc_bsort_par_run(nt, bsort_par_worker, bsort_par_stop, ptr::addr_of_mut!(job).cast(),))?;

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
                        merge_sorted_slices(&src[lo..mid], &src[mid..hi], &mut dst[lo..hi], compare);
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
        fallible_introsort_stoppable(&mut s.entries, depth, &mut |a, b| Ok(compare(a, b)), &mut || Ok(false))
    }
}
