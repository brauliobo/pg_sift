//! Pure-Rust portable partition key bounds and ranges (`src/core/range.c`).

use core::cmp::Ordering;

pub use sift_abi::range::{
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_BOUND_TID_MAX, SIFT_KEY_DESC,
    SIFT_KEY_NULLS_FIRST, SiftBound, SiftComp, SiftKeyRange, SiftRange,
};

/// Binary searches `[0..n)` via `at(i)` for elements below `key`.
pub(crate) fn count_below_fn(
    n: u32,
    key: &SiftBound,
    inclusive: bool,
    mut at: impl FnMut(u32) -> SiftBound,
) -> u32 {
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let elem = at(mid);
        let c = elem.cmp_bytes(key);
        if c < 0 || (inclusive && c == 0) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Computes the contiguous partition span `[first, last)` overlapping `keys`.
pub fn range_span(
    n: u32,
    keys: &SiftRange,
    shared: bool,
    mut at: impl FnMut(u32) -> SiftBound,
) -> (u32, u32) {
    let upto = count_below_fn(n, &keys.lo, !shared, &mut at);
    let f = upto.saturating_sub(1);
    let l = if keys.unbounded_hi() {
        n
    } else {
        count_below_fn(n, &keys.hi, false, &mut at)
    };
    (f, l.max(f))
}

fn count_hi_below(ranges: &[SiftRange], cand: &[u32], c: usize, lo: &SiftBound) -> usize {
    let mut a = 0usize;
    let mut b = c;
    while a < b {
        let mid = a + (b - a) / 2;
        if ranges[cand[mid] as usize].hi.cmp_bytes(lo) < 0 {
            a = mid + 1;
        } else {
            b = mid;
        }
    }
    a
}

/// Weighted interval scheduling: returns the maximum-weight subset of strictly apart
/// ranges `ranges[0..n]` (with `ranges[a].hi < ranges[b].lo`).
pub fn range_apart(ranges: &[SiftRange], weights: &[u64]) -> Vec<u32> {
    let n = ranges.len().min(weights.len());
    if n == 0 {
        return Vec::new();
    }
    let mut cand: Vec<u32> = (0..n as u32).collect();
    sift_host::sort::sort_unstable_by(&mut cand[..], &mut |&x, &y| match ranges[x as usize]
        .hi
        .cmp_bytes(&ranges[y as usize].hi)
        .cmp(&0)
    {
        Ordering::Equal => x.cmp(&y),
        ord => ord,
    });

    let mut before = vec![0usize; n];
    let mut best = vec![0u64; n + 1];
    let mut used = vec![false; n];

    for c in 0..n {
        let idx = cand[c] as usize;
        let b = count_hi_below(ranges, &cand, c, &ranges[idx].lo);
        before[c] = b;
        let take = best[b].wrapping_add(weights[idx]);
        used[c] = take > best[c];
        best[c + 1] = if used[c] { take } else { best[c] };
    }

    let mut chosen = Vec::new();
    let mut c = n;
    while c > 0 {
        if !used[c - 1] {
            c -= 1;
        } else {
            chosen.push(cand[c - 1]);
            c = before[c - 1];
        }
    }
    chosen.reverse();
    chosen
}
