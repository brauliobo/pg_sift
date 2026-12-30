#![forbid(unsafe_code)]

//! Safe galloping search, page-hit matching, and block-address index builders
//! for Format 1 keyed units.

/// Threshold factor for switching from linear merge to galloping bisect per page.
pub const FIND_ROWS_BISECT: usize = 4;

/// Galloping lower-bound search for first index `>= lo` where `arr[idx] >= want`.
#[inline]
#[must_use]
pub fn gallop_lower_bound<T: Ord>(arr: &[T], mut lo: usize, want: T) -> usize {
    let n = arr.len();
    let mut hi = lo;
    let mut step = 1usize;
    while let Some(v) = arr.get(hi) {
        if *v >= want {
            break;
        }
        lo = hi + 1;
        hi = (hi + step).min(n);
        step *= 2;
    }
    lo + arr[lo..hi].partition_point(|x| *x < want)
}

/// Matches sorted `keys` on block `blk` against page offsets `ko`,
/// appending matching `(row, key)` pairs into `rows`/`at` starting at `found` and returning the new count.
pub fn match_page_hits(
    keys: &[u64],
    blk: u32,
    ko: &[u16],
    r0: usize,
    rows: &mut [u32],
    at: &mut [u64],
    mut found: usize,
) -> usize {
    let r1 = r0 + ko.len();
    let ke = keys.len();
    let mut k = 0usize;
    if ko.len() * FIND_ROWS_BISECT < ke {
        for (idx, &koff) in ko.iter().enumerate() {
            if k >= ke {
                break;
            }
            let want = (u64::from(blk) << 16) | u64::from(koff);
            k = gallop_lower_bound(keys, k, want);
            if k < ke && keys[k] == want {
                rows[found] = (r0 + idx) as u32;
                at[found] = keys[k];
                found += 1;
                k += 1;
            }
        }
    } else {
        let mut r = r0;
        for &key in &keys[..ke] {
            let off = (key & 0xFFFF) as u16;
            r += ko[r - r0..].iter().take_while(|&&o| o < off).count();
            if r < r1 && ko[r - r0] == off {
                rows[found] = r as u32;
                at[found] = key;
                found += 1;
            }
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
        i += keys[i..]
            .iter()
            .take_while(|&&k| u64::from((k >> 16) as u32) - u64::from(blk0) == b as u64)
            .count();
    }
    first[span] = keys.len() as u32;
}
