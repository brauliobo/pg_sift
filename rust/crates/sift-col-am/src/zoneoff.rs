//! Pure-Rust piecewise-constant timezone offset table math (`src/core/zoneoff.c`).

pub(crate) use crate::pg::{END_TIMESTAMP, MIN_TIMESTAMP};

pub use sift_abi::pg::USECS_PER_SEC;

pub const SECS_PER_DAY: i64 = 86_400;
pub use sift_abi::pg::USECS_PER_DAY;

pub(crate) const ZONE_MARGIN: i64 = 3 * USECS_PER_DAY;
pub const UNIX_TO_PG_SECS: i64 = SECS_PER_DAY * 10_957;

/// Floor division of microseconds to whole seconds (matching C floor toward `-inf`).
#[inline]
pub const fn floor_secs(us: i64) -> i64 {
    let q = us / USECS_PER_SEC;
    let r = us % USECS_PER_SEC;
    q - if r < 0 { 1 } else { 0 }
}

/// Computes the clamped `[start, end]` coverage window around `[lo, hi]`.
#[inline]
pub const fn cover_window(lo: i64, hi: i64) -> (i64, i64) {
    let start = if lo < MIN_TIMESTAMP + ZONE_MARGIN {
        MIN_TIMESTAMP
    } else {
        lo - ZONE_MARGIN
    };
    let end = if hi > END_TIMESTAMP - ZONE_MARGIN {
        END_TIMESTAMP
    } else {
        hi + ZONE_MARGIN
    };
    (start, end)
}

/// Binary searches sorted `from` start timestamps for the piece containing `t`.
pub fn zone_piece(from: &[i64], t: i64) -> usize {
    if from.is_empty() {
        return 0;
    }
    let mut lo = 0usize;
    let mut hi = from.len() - 1;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if from[mid] <= t {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Resolves the UTC offset (microseconds) for a local timestamp `local` using covered
/// `(from, off)` pieces, handling DST overlaps and spring-forward gaps identically to C.
pub fn zone_local_offset_in(from: &[i64], off: &[i64], local: i64) -> i64 {
    let n = from.len().min(off.len());
    if n == 0 {
        return 0;
    }
    let near = zone_piece(&from[..n], local);
    let first = near.saturating_sub(2);
    let last = (near + 2).min(n - 1);
    let mut gap = near;
    let mut i = last;
    loop {
        let off_i = off[i];
        let from_i = from[i];
        let t = local - off_i;
        let before_next = i + 1 == n || t < from[i + 1];
        if t >= from_i && before_next {
            return off_i;
        }
        if i + 1 < n {
            let from_next = from[i + 1];
            let off_next = off[i + 1];
            if t >= from_next && local - off_next < from_next {
                gap = i;
            }
        }
        if i == first {
            break;
        }
        i -= 1;
    }
    off[gap]
}
