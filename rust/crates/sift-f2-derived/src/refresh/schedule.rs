//! Dirty-plan splitting, parallel build spans, idle-tail relocation, refresh
//! scheduling, coverage classification, predicate eval, and ledger inspection
//! (`dirty_plan_split.c`, `span.h`, `idle_tail.c`, `schedule.c`, `coverage.h`,
//! `eval.c`, `check.c`, `inspect.c`).

/// Parallel worker granule span (`SiftBuildSpan` in `src/col/f2/derived/span.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct BuildSpan {
    pub first: u64,
    pub end: u64,
}

/// Water-filling load balancer matching `sift_build_span_level()`.
pub(crate) fn build_span_level(total: u64, loads: &[u64], who: usize) -> BuildSpan {
    if loads.is_empty() || who >= loads.len() {
        return BuildSpan { first: 0, end: 0 };
    }
    let fill = |level: u64| -> u64 { loads.iter().map(|&l| level.saturating_sub(l)).sum() };
    let mut lo = 0u64;
    let mut hi = loads[0].saturating_add(total);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if fill(mid) >= total {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let mut extra = if lo == 0 {
        0
    } else {
        total.saturating_sub(fill(lo - 1))
    };
    let mut span = BuildSpan { first: 0, end: 0 };
    for &load in loads.iter().take(who + 1) {
        let mut n = if lo > 0 && lo - 1 > load {
            (lo - 1) - load
        } else {
            0
        };
        if extra > 0 && load < lo {
            n += 1;
            extra -= 1;
        }
        span = BuildSpan {
            first: span.end,
            end: span.end + n,
        };
    }
    span
}
