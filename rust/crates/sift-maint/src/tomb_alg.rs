//! Pure-Rust tombstone-log sorting, merging, pruning, and galloping search algorithms
//! (`src/core/f1/tomb/{tomb,iter}.c`, `r3_f1_ct_ffi/core_tomb.rs`).

use sift_abi::pg::FROZEN_XID;
pub const TOMB_LOCK_KIND: u16 = 3;

const TOMB_RADIX_BITS: usize = 11;
const TOMB_RADIX_BUCKETS: usize = 1 << TOMB_RADIX_BITS;
const TOMB_RADIX_MASK: u64 = (TOMB_RADIX_BUCKETS - 1) as u64;
const TOMB_RADIX_MIN: usize = 256;

/// Trait abstracting fields of `SiftTomb` used by sort/merge/search algorithms.
pub trait TombRec: Copy + Default {
    fn tomb_key(&self) -> u64;
    fn tomb_seq(&self) -> u32;
    fn tomb_xid(&self) -> u32;
    fn tomb_kind(&self) -> u16;
}

/// Stable radix sort on `key` (preserving ascending `seq`) matching `tomb_sort`.
pub fn tomb_radix_sort<T: TombRec>(slice: &mut [T]) {
    let len = slice.len();
    if len <= 1 {
        return;
    }
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    let mut sorted = true;
    for i in 0..len {
        let k = slice[i].tomb_key();
        if k < lo {
            lo = k;
        }
        if k > hi {
            hi = k;
        }
        if i > 0 && slice[i - 1].tomb_key() > k {
            sorted = false;
        }
    }
    if sorted {
        return;
    }
    if len < TOMB_RADIX_MIN {
        slice.sort_unstable_by(|x, y| {
            x.tomb_key()
                .cmp(&y.tomb_key())
                .then_with(|| x.tomb_seq().cmp(&y.tomb_seq()))
        });
        return;
    }
    let mut aux = vec![T::default(); len];
    let mut src_is_slice = true;
    let span = hi - lo;
    let mut shift = 0usize;
    while shift < 64 && (span >> shift) != 0 {
        let mut count = [0usize; TOMB_RADIX_BUCKETS + 1];
        let (src, dst): (&[T], &mut [T]) = if src_is_slice {
            (slice, &mut aux)
        } else {
            (&aux, slice)
        };
        for item in src.iter() {
            let d = (((item.tomb_key() - lo) >> shift) & TOMB_RADIX_MASK) as usize;
            count[d + 1] += 1;
        }
        let d0 = (((src[0].tomb_key() - lo) >> shift) & TOMB_RADIX_MASK) as usize;
        if count[d0 + 1] == len {
            shift += TOMB_RADIX_BITS;
            continue;
        }
        for d in 0..TOMB_RADIX_BUCKETS {
            count[d + 1] += count[d];
        }
        for item in src.iter() {
            let d = (((item.tomb_key() - lo) >> shift) & TOMB_RADIX_MASK) as usize;
            dst[count[d]] = *item;
            count[d] += 1;
        }
        src_is_slice = !src_is_slice;
        shift += TOMB_RADIX_BITS;
    }
    if !src_is_slice {
        slice.copy_from_slice(&aux);
    }
}

/// Drops spent row locks preceded by a later non-lock entry of the same `(key, xid)`.
pub fn drop_spent_locks<T: TombRec>(s: &mut [T]) -> usize {
    let len = s.len();
    let mut k = 0usize;
    for i in 0..len {
        let keep = s[i].tomb_kind() != TOMB_LOCK_KIND
            || i + 1 == len
            || s[i + 1].tomb_key() != s[i].tomb_key()
            || s[i + 1].tomb_xid() != s[i].tomb_xid()
            || s[i + 1].tomb_kind() == TOMB_LOCK_KIND;
        if keep {
            s[k] = s[i];
            k += 1;
        }
    }
    k
}

/// Back-to-front merge of sorted `b` into sorted `a[..na]` inside `a[..na + b.len()]`.
pub fn merge_tombs_in_place<T: TombRec>(a: &mut [T], na: usize, b: &[T]) {
    let mut i = na;
    let mut j = b.len();
    let mut k = i + j;
    while j > 0 {
        k -= 1;
        let take_a = i > 0 && {
            let xa = &a[i - 1];
            let xb = &b[j - 1];
            xa.tomb_key() > xb.tomb_key()
                || (xa.tomb_key() == xb.tomb_key() && xa.tomb_seq() > xb.tomb_seq())
        };
        if take_a {
            i -= 1;
            a[k] = a[i];
        } else {
            j -= 1;
            a[k] = b[j];
        }
    }
}

/// Binary searches for the contiguous run of `key` in sorted `s`, returning `(start, count)`.
pub fn find_tomb_run<T: TombRec>(s: &[T], key: u64) -> (usize, usize) {
    let lo = s.partition_point(|e| e.tomb_key() < key);
    let mut cnt = 0usize;
    while lo + cnt < s.len() && s[lo + cnt].tomb_key() == key {
        cnt += 1;
    }
    (lo, cnt)
}

/// Checks if sorted `s` contains any non-frozen entry with `lo <= key <= hi`.
pub fn tomb_run_in_range<T: TombRec>(s: &[T], lo: u64, hi: u64) -> bool {
    let start = s.partition_point(|e| e.tomb_key() < lo);
    for e in &s[start..] {
        if e.tomb_key() > hi {
            break;
        }
        if e.tomb_xid() != FROZEN_XID {
            return true;
        }
    }
    false
}

/// Exponential gallop forward from `from` in sorted `s` to first index with `key >= target`.
pub fn tomb_gallop<T: TombRec>(s: &[T], from: usize, key: u64) -> usize {
    let len = s.len();
    if from >= len {
        return len.min(from);
    }
    if s[from].tomb_key() >= key {
        return from;
    }
    let mut lo = from;
    let mut step = 1usize;
    while lo + step < len && s[lo + step].tomb_key() < key {
        lo += step;
        step <<= 1;
    }
    let hi = (lo + step).min(len);
    lo + s[lo..hi].partition_point(|e| e.tomb_key() < key)
}

/// Computes range `(first, count)` in sorted `s` with `lo <= key <= hi`.
pub fn tomb_range_span<T: TombRec>(s: &[T], lo: u64, hi: u64) -> (usize, usize) {
    let first = s.partition_point(|e| e.tomb_key() < lo);
    let end = first + s[first..].partition_point(|e| e.tomb_key() <= hi);
    (first, end - first)
}
