//! Live C-ABI exports for `src/col/f2/prefetch/prefetch.h`, replacing
//! `src/col/f2/prefetch/prefetch.c` (111 LOC).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use crate::c_host::{sift_host_free, sift_host_limit_get};

use crate::agg::exec::abi::vec::{host_alloc_huge, host_realloc_huge, sift_host_current_mcxt};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_PF_MAX_GAP_PAGES;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_PF_MIN_PAGES;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_PF_SINGLE_MIN_PAGES;
const SIFT_PF_BUDGET_PAGES: i64 = 8192;

/// C-ABI mirror of `SiftPfRun` (`src/col/f2/prefetch/prefetch.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPfRun {
    pub first: u64,
    pub npages: u32,
}

/// C-ABI mirror of `SiftPfPlan` (`src/col/f2/prefetch/prefetch.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPfPlan {
    pub runs: *mut CSiftPfRun,
    pub nruns: u32,
    pub total_pages: u64,
    pub cursor_run: u32,
    pub cursor_page: u32,
}

/// Callback type for `SiftPfRange`.
pub type SiftPfRangeFn =
    unsafe extern "C" fn(ctx: *mut c_void, g: u32, off: *mut u64, len: *mut u32) -> bool;

/// Builds ascending disjoint survivor spans from `skipped[0..n)` (`sift_pf_survivor_spans`).
///
/// # Safety
/// `skipped` (length `n`) and `spans` must be valid pointers.
pub unsafe fn sift_pf_survivor_spans(
    skipped: *const bool,
    g0: u32,
    n: u32,
    spans: *mut [u32; 2],
) -> c_int {
    let mut ns = 0usize;
    if n == 0 || skipped.is_null() || spans.is_null() {
        return 0;
    }
    // SAFETY: `skipped` has `n` readable bools.
    let sk = unsafe { slice::from_raw_parts(skipped, n as usize) };
    for (i, &is_skip) in sk.iter().enumerate() {
        if is_skip {
            continue;
        }
        let g = g0 + i as u32;
        if ns > 0 {
            // SAFETY: `ns - 1` is within caller's `spans` buffer.
            let prev = unsafe { &mut *spans.add(ns - 1) };
            if prev[1] == g {
                prev[1] += 1;
                continue;
            }
        }
        // SAFETY: `ns` is within caller's `spans` buffer.
        unsafe { *spans.add(ns) = [g, g + 1] };
        ns += 1;
    }
    ns as c_int
}

/// Returns whether prefetch window `window_index` should be read ahead (`sift_pf_window_wanted`).
pub fn sift_pf_window_wanted(window_index: u32, dense: bool) -> bool {
    window_index == 0 || dense
}

/// Frees a `SiftPfPlan` (`sift_pf_free`).
///
/// # Safety
/// `plan` must be null or a valid pointer returned by `sift_pf_plan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pf_free(plan: *mut CSiftPfPlan) {
    if plan.is_null() {
        return;
    }
    // SAFETY: frees `runs` and `plan` in PG context.
    unsafe {
        if !(*plan).runs.is_null() {
            sift_host_free((*plan).runs.cast());
        }
        sift_host_free(plan.cast());
    }
}

/// Builds a page prefetch plan from granule spans (`sift_pf_plan`).
///
/// # Safety
/// `range`, `ctx`, and `spans` (length `nspans`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pf_plan(
    range: SiftPfRangeFn,
    ctx: *mut c_void,
    section_off: u64,
    page_payload: u32,
    spans: *const [u32; 2],
    nspans: c_int,
) -> *mut CSiftPfPlan {
    // SAFETY: queries `CurrentMemoryContext`.
    let cx = unsafe { sift_host_current_mcxt() };
    // SAFETY: allocates zeroed `CSiftPfPlan`.
    let Ok(p_raw) =
        (unsafe { host_alloc_huge(cx, size_of::<CSiftPfPlan>(), 8, true, ptr::null_mut()) })
    else {
        return ptr::null_mut();
    };
    let plan_p = p_raw.cast::<CSiftPfPlan>();
    // SAFETY: `plan_p` is valid and zeroed.
    let plan = unsafe { &mut *plan_p };
    let mut cap = 0u32;
    let mut ngranules = 0u32;
    // SAFETY: queries optional `pf_budget_pages` limit.
    let budget =
        unsafe { sift_host_limit_get(c"pf_budget_pages".as_ptr(), SIFT_PF_BUDGET_PAGES) } as u64;
    let payload = u64::from(page_payload);

    'outer: for i in 0..nspans.max(0) as usize {
        // SAFETY: `i < nspans`.
        let [start_g, end_g] = unsafe { *spans.add(i) };
        for g in start_g..end_g {
            let mut off = 0u64;
            let mut len = 0u32;
            // SAFETY: `range` is a pure read-only granule directory lookup.
            if !unsafe { range(ctx, g, &mut off, &mut len) } || len == 0 {
                continue;
            }
            ngranules += 1;
            let first = (section_off + off) / payload;
            let last = (section_off + off + u64::from(len) - 1) / payload;
            if plan.nruns > 0 {
                // SAFETY: `plan.nruns - 1 < cap`.
                let r = unsafe { &mut *plan.runs.add((plan.nruns - 1) as usize) };
                if first <= r.first + u64::from(r.npages) + SIFT_PF_MAX_GAP_PAGES {
                    let end = (r.first + u64::from(r.npages)).max(last + 1);
                    plan.total_pages += end - (r.first + u64::from(r.npages));
                    r.npages = (end - r.first) as u32;
                    if plan.total_pages >= budget {
                        break 'outer;
                    }
                    continue;
                }
            }
            if plan.nruns == cap {
                let ncap = if cap != 0 { cap * 2 } else { 16 };
                let bytes = (ncap as usize) * size_of::<CSiftPfRun>();
                let new_runs = if plan.runs.is_null() {
                    // SAFETY: allocates runs array.
                    unsafe { host_alloc_huge(cx, bytes, 8, false, ptr::null_mut()) }
                } else {
                    // SAFETY: reallocates runs array.
                    unsafe { host_realloc_huge(plan.runs.cast(), bytes, ptr::null_mut()) }
                };
                let Ok(ptr_r) = new_runs else {
                    // SAFETY: frees partial plan on OOM.
                    unsafe { sift_pf_free(plan_p) };
                    return ptr::null_mut();
                };
                plan.runs = ptr_r.cast::<CSiftPfRun>();
                cap = ncap;
            }
            // SAFETY: `plan.nruns < cap`.
            unsafe {
                *plan.runs.add(plan.nruns as usize) = CSiftPfRun {
                    first,
                    npages: (last - first + 1) as u32,
                };
            }
            plan.nruns += 1;
            plan.total_pages += last - first + 1;
            if plan.total_pages >= budget {
                break 'outer;
            }
        }
    }

    let min_pages = if ngranules <= 1 {
        SIFT_PF_SINGLE_MIN_PAGES
    } else {
        SIFT_PF_MIN_PAGES
    };
    if plan.total_pages < min_pages {
        // SAFETY: plan below threshold; frees and returns NULL.
        unsafe { sift_pf_free(plan_p) };
        return ptr::null_mut();
    }
    plan_p
}

/// Emits up to `max` ascending page indices from `plan` (`sift_pf_batch`).
///
/// # Safety
/// `plan` and `pages` (length `max`) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pf_batch(plan: *mut CSiftPfPlan, max: u32, pages: *mut u64) -> u32 {
    // SAFETY: `plan` is valid.
    let p = unsafe { &mut *plan };
    let mut n = 0u32;
    while n < max && p.cursor_run < p.nruns {
        // SAFETY: `p.cursor_run < p.nruns`.
        let r = unsafe { &*p.runs.add(p.cursor_run as usize) };
        // SAFETY: `n < max`.
        unsafe { *pages.add(n as usize) = r.first + u64::from(p.cursor_page) };
        n += 1;
        p.cursor_page += 1;
        if p.cursor_page == r.npages {
            p.cursor_run += 1;
            p.cursor_page = 0;
        }
    }
    n
}

const _: () = {
    assert!(size_of::<CSiftPfPlan>() == 32);
    assert!(offset_of!(CSiftPfPlan, total_pages) == 16);
    assert!(offset_of!(CSiftPfPlan, cursor_page) == 28);
};
