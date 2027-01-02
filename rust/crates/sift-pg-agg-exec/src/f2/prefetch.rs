use crate::abi::vec::{allocate, resize, sift_host_current_mcxt};
use crate::c::{sift_host_free, sift_host_limit_get};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_pg_base::abi::consts::{SIFT_PF_MAX_GAP_PAGES, SIFT_PF_MIN_PAGES, SIFT_PF_SINGLE_MIN_PAGES};
const SIFT_PF_BUDGET_PAGES: i64 = 8192;
pub use sift_pg_col::host::types::agg::{CSiftPfPlan, CSiftPfRun};
pub type SiftPfRangeFn = unsafe extern "C" fn(ctx: *mut c_void, g: u32, off: *mut u64, len: *mut u32) -> bool;
pub unsafe fn sift_pf_survivor_spans(skipped: &[bool], g0: u32, n: u32, spans: *mut [u32; 2]) -> c_int {
    if n == 0 || skipped.is_empty() || spans.is_null() {
        return 0;
    }
    let spans = unsafe { crate::guard::opt_slice_mut(spans, n as usize) };
    let mut ns = 0usize;
    for (i, &is_skip) in skipped.iter().enumerate() {
        if is_skip {
            continue;
        }
        let g = g0 + i as u32;
        if ns > 0 && spans[ns - 1][1] == g {
            spans[ns - 1][1] += 1;
            continue;
        }
        spans[ns] = [g, g + 1];
        ns += 1;
    }
    ns as i32
}
pub fn sift_pf_window_wanted(window_index: u32, dense: bool) -> bool {
    window_index == 0 || dense
}
pub unsafe extern "C" fn sift_pf_free(plan: *mut CSiftPfPlan) {
    if plan.is_null() {
        return;
    }
    unsafe {
        if !(*plan).runs.is_null() {
            sift_host_free((*plan).runs);
        }
        sift_host_free(plan);
    }
}
pub unsafe extern "C" fn sift_pf_plan(
    range: SiftPfRangeFn,
    ctx: *mut c_void,
    section_off: u64,
    page_payload: u32,
    spans: *const [u32; 2],
    nspans: c_int,
) -> *mut CSiftPfPlan {
    unsafe {
        let cx = sift_host_current_mcxt();
        let p_raw = sift_pg_base::pg::error::callback_result(allocate(cx, size_of::<CSiftPfPlan>(), 8, true));
        let plan_p = p_raw.cast::<CSiftPfPlan>();
        let plan = &mut *plan_p;
        let (mut cap, mut ngranules) = (0u32, 0u32);
        let budget = sift_host_limit_get(c"pf_budget_pages".as_ptr(), SIFT_PF_BUDGET_PAGES) as u64;
        let payload = u64::from(page_payload);
        let spans_s = crate::guard::opt_slice(spans, nspans.max(0) as usize);
        'outer: for &[start_g, end_g] in spans_s {
            for g in start_g..end_g {
                let (mut off, mut len) = (0u64, 0u32);
                if !range(ctx, g, &mut off, &mut len) || len == 0 {
                    continue;
                }
                ngranules += 1;
                let first = (section_off + off) / payload;
                let last = (section_off + off + u64::from(len) - 1) / payload;
                if plan.nruns > 0 {
                    let r = &mut crate::guard::opt_slice_mut(plan.runs, cap as usize)[(plan.nruns - 1) as usize];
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
                        allocate(cx, bytes, 8, false)
                    } else {
                        resize(plan.runs.cast(), bytes)
                    };
                    let Ok(ptr_r) = new_runs else {
                        sift_pf_free(plan_p);
                        return ptr::null_mut();
                    };
                    plan.runs = ptr_r.cast::<CSiftPfRun>();
                    cap = ncap;
                }
                crate::guard::opt_slice_mut(plan.runs, cap as usize)[plan.nruns as usize] =
                    CSiftPfRun { first, npages: (last - first + 1) as u32 };
                plan.nruns += 1;
                plan.total_pages += last - first + 1;
                if plan.total_pages >= budget {
                    break 'outer;
                }
            }
        }
        let min_pages = if ngranules <= 1 { SIFT_PF_SINGLE_MIN_PAGES } else { SIFT_PF_MIN_PAGES };
        if plan.total_pages < min_pages {
            sift_pf_free(plan_p);
            return ptr::null_mut();
        }
        plan_p
    }
}
pub unsafe extern "C" fn sift_pf_batch(plan: *mut CSiftPfPlan, max: u32, pages: *mut u64) -> u32 {
    let (p, runs, out) = unsafe {
        let p = &mut *plan;
        let runs = crate::guard::opt_slice(p.runs, p.nruns as usize);
        (p, runs, crate::guard::opt_slice_mut(pages, max as usize))
    };
    let mut n = 0u32;
    for (slot, dst) in out.iter_mut().enumerate() {
        let Some(r) = runs.get(p.cursor_run as usize) else { break };
        *dst = r.first + u64::from(p.cursor_page);
        n = slot as u32 + 1;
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
