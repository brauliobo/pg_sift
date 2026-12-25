#![forbid(unsafe_code)]

//! Safe galloping search, page-hit matching, and block-address index builders
//! for Format 1 keyed units (`src/col/f1/unit_find.c` / `flip2_f1/unit_find.rs`).

/// Threshold factor for switching from linear merge to galloping bisect per page.
pub const FIND_ROWS_BISECT: usize = 4;

/// Galloping lower-bound search for first index `>= lo` where `arr[idx] >= want`.
#[inline]
#[must_use]
pub fn gallop_lower_bound<T: Ord>(arr: &[T], mut lo: usize, want: T) -> usize {
    let n = arr.len();
    let mut hi = lo;
    let mut step = 1usize;
    while hi < n && arr[hi] < want {
        lo = hi + 1;
        hi = (hi + step).min(n);
        step *= 2;
    }
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if arr[m] < want {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    lo
}

/// Matches sorted `keys[ks..ke]` on block `blk` against page offsets `ko[0..(r1 - r0)]`,
/// appending matching `(row, key)` pairs into `rows`/`at` starting at `found` and returning the new count.
#[allow(clippy::too_many_arguments)]
pub fn match_page_hits(
    keys: &[u64],
    k_range: (usize, usize),
    blk: u32,
    ko: &[u16],
    r_range: (usize, usize),
    rows: &mut [u32],
    at: &mut [u64],
    mut found: usize,
) -> usize {
    let (ks, ke) = k_range;
    let (r0, r1) = r_range;
    let mut r = r0;
    let mut k = ks;
    if (r1 - r0) * FIND_ROWS_BISECT < ke - ks {
        while r < r1 && k < ke {
            let want = (u64::from(blk) << 16) | u64::from(ko[r - r0]);
            k = gallop_lower_bound(&keys[..ke], k, want);
            if k < ke && keys[k] == want {
                rows[found] = r as u32;
                at[found] = keys[k];
                found += 1;
                k += 1;
            }
            r += 1;
        }
    } else {
        while k < ke {
            let off = (keys[k] & 0xFFFF) as u16;
            while r < r1 && ko[r - r0] < off {
                r += 1;
            }
            if r < r1 && ko[r - r0] == off {
                rows[found] = r as u32;
                at[found] = keys[k];
                found += 1;
            }
            k += 1;
        }
    }
    found
}

/// Populates block-offset table `first[0..=span]` from ascending `keys` starting at `blk0`.
pub fn fill_addr_idx_first(keys: &[u64], blk0: u32, first: &mut [u32]) {
    let span = first.len().saturating_sub(1);
    let mut i = 0usize;
    for (b, slot) in first[..span].iter_mut().enumerate() {
        *slot = i as u32;
        while i < keys.len() && u64::from((keys[i] >> 16) as u32) - u64::from(blk0) == b as u64 {
            i += 1;
        }
    }
    first[span] = keys.len() as u32;
}
