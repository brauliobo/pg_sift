//! Non-monomorphizing slice sorting helpers for cold call sites.
//!
//! `core::slice::sort_by` and `sort_unstable_by` instantiate `driftsort`/`ipnsort`
//! and `small_sort_network` (~10-17 KB of `.text`) per `(T, closure)` pair.
//! Routing cold call sites through these helpers keeps `driftsort`/`ipnsort`
//! instantiated once for `usize` indices and applies the resulting permutation
//! in place via a tiny per-`T` swap adapter.

use core::cmp::Ordering;

/// Inline stack index buffer threshold to avoid heap allocation on small slices.
const STACK_CAP: usize = 32;

trait SortTarget {
    fn len(&self) -> usize;
    fn cmp_idx(&mut self, a: usize, b: usize) -> Ordering;
    fn swap_idx(&mut self, a: usize, b: usize);
}

struct SliceTarget<'a, T> {
    slice: &'a mut [T],
    cmp: &'a mut dyn FnMut(&T, &T) -> Ordering,
}

impl<T> SortTarget for SliceTarget<'_, T> {
    fn len(&self) -> usize {
        self.slice.len()
    }

    fn cmp_idx(&mut self, a: usize, b: usize) -> Ordering {
        (self.cmp)(&self.slice[a], &self.slice[b])
    }

    fn swap_idx(&mut self, a: usize, b: usize) {
        self.slice.swap(a, b);
    }
}

#[inline(never)]
fn apply_permutation(idx: &mut [usize], target: &mut dyn SortTarget) {
    for i in 0..idx.len() {
        if idx[i] == i {
            continue;
        }
        let mut cur = i;
        while idx[cur] != i {
            let next = idx[cur];
            target.swap_idx(cur, next);
            idx[cur] = cur;
            cur = next;
        }
        idx[cur] = cur;
    }
}

#[inline(never)]
fn sort_indices(idx: &mut [usize], target: &mut dyn SortTarget, stable: bool) {
    if stable {
        idx.sort_by(|&a, &b| target.cmp_idx(a, b));
    } else {
        idx.sort_unstable_by(|&a, &b| target.cmp_idx(a, b));
    }
}

#[inline(never)]
fn sort_erased(target: &mut dyn SortTarget, stable: bool) {
    let n = target.len();
    if n <= 1 {
        return;
    }
    if n <= STACK_CAP {
        let mut stack = [0usize; STACK_CAP];
        let idx = &mut stack[..n];
        for (i, slot) in idx.iter_mut().enumerate() {
            *slot = i;
        }
        sort_indices(idx, target, stable);
        apply_permutation(idx, target);
    } else {
        let mut idx: Vec<usize> = (0..n).collect();
        sort_indices(&mut idx, target, stable);
        apply_permutation(&mut idx, target);
    }
}

/// Stable comparator-erased sort for cold call sites.
#[inline(never)]
pub fn sort_by<T>(slice: &mut [T], cmp: &mut dyn FnMut(&T, &T) -> Ordering) {
    if slice.len() <= 1 {
        return;
    }
    let mut target = SliceTarget { slice, cmp };
    sort_erased(&mut target, true);
}

/// Unstable comparator-erased sort for cold call sites.
#[inline(never)]
pub fn sort_unstable_by<T>(slice: &mut [T], cmp: &mut dyn FnMut(&T, &T) -> Ordering) {
    if slice.len() <= 1 {
        return;
    }
    let mut target = SliceTarget { slice, cmp };
    sort_erased(&mut target, false);
}

/// Stable `Ord` sort for cold call sites.
#[inline]
pub fn sort<T: Ord>(slice: &mut [T]) {
    sort_by(slice, &mut Ord::cmp);
}

/// Unstable `Ord` sort for cold call sites.
#[inline]
pub fn sort_unstable<T: Ord>(slice: &mut [T]) {
    sort_unstable_by(slice, &mut Ord::cmp);
}

/// Stable key-extracted sort for cold call sites.
#[inline]
pub fn sort_by_key<T, K: Ord, F: FnMut(&T) -> K>(slice: &mut [T], mut key: F) {
    sort_by(slice, &mut |a, b| key(a).cmp(&key(b)));
}

/// Fallible partition point in `[start, end)` for `u64` indices with arbitrary error type `E`.
#[inline]
pub fn try_partition_point_u64_err<E>(
    start: u64,
    end: u64,
    mut pred: impl FnMut(u64) -> Result<bool, E>,
) -> Result<u64, E> {
    let mut base = start;
    let mut size = end.saturating_sub(start);
    while size > 0 {
        let half = size / 2;
        let mid = base + half;
        if pred(mid)? {
            base = mid + 1;
            size -= half + 1;
        } else {
            size = half;
        }
    }
    Ok(base)
}

/// Fallible partition point in `[start, end)` for `u64` indices returning `SiftError`.
#[inline]
pub fn try_partition_point_u64(
    start: u64,
    end: u64,
    pred: impl FnMut(u64) -> Result<bool, crate::SiftError>,
) -> Result<u64, crate::SiftError> {
    try_partition_point_u64_err(start, end, pred)
}

/// Partition point in `[start, end)` for `u64` indices.
#[inline]
pub fn partition_point_u64(start: u64, end: u64, mut pred: impl FnMut(u64) -> bool) -> u64 {
    match try_partition_point_u64_err::<core::convert::Infallible>(start, end, |i| Ok(pred(i))) {
        Ok(v) => v,
    }
}

/// Partition point in `[start, end)`: returns the first `i` where `!pred(i)`, or `end`.
#[inline]
pub fn partition_point_usize(
    start: usize,
    end: usize,
    mut pred: impl FnMut(usize) -> bool,
) -> usize {
    partition_point_u64(start as u64, end as u64, |i| pred(i as usize)) as usize
}

/// Fallible partition point in `[start, end)` with arbitrary error type `E`.
#[inline]
pub fn try_partition_point_usize_err<E>(
    start: usize,
    end: usize,
    mut pred: impl FnMut(usize) -> Result<bool, E>,
) -> Result<usize, E> {
    Ok(try_partition_point_u64_err(start as u64, end as u64, |i| pred(i as usize))? as usize)
}

/// Fallible partition point in `[start, end)` returning `SiftError`.
#[inline]
pub fn try_partition_point_usize(
    start: usize,
    end: usize,
    pred: impl FnMut(usize) -> Result<bool, crate::SiftError>,
) -> Result<usize, crate::SiftError> {
    try_partition_point_usize_err(start, end, pred)
}

/// Fallible binary search in `[start, end)` for `u64` indices with arbitrary error type `E`.
#[inline]
pub fn try_binary_search_u64_err<E>(
    start: u64,
    end: u64,
    mut cmp: impl FnMut(u64) -> Result<Ordering, E>,
) -> Result<Result<u64, u64>, E> {
    let mut base = start;
    let mut size = end.saturating_sub(start);
    while size > 0 {
        let half = size / 2;
        let mid = base + half;
        match cmp(mid)? {
            Ordering::Less => {
                base = mid + 1;
                size -= half + 1;
            }
            Ordering::Greater => size = half,
            Ordering::Equal => return Ok(Ok(mid)),
        }
    }
    Ok(Err(base))
}

/// Fallible binary search in `[start, end)` for `u64` indices returning `SiftError`.
#[inline]
pub fn try_binary_search_u64(
    start: u64,
    end: u64,
    cmp: impl FnMut(u64) -> Result<Ordering, crate::SiftError>,
) -> Result<Result<u64, u64>, crate::SiftError> {
    try_binary_search_u64_err(start, end, cmp)
}

/// Binary search in `[start, end)` using `cmp(idx)` (`element.cmp(target)`).
#[inline]
pub fn binary_search_usize(
    start: usize,
    end: usize,
    mut cmp: impl FnMut(usize) -> Ordering,
) -> Result<usize, usize> {
    match try_binary_search_u64_err::<core::convert::Infallible>(start as u64, end as u64, |i| {
        Ok(cmp(i as usize))
    }) {
        Ok(Ok(v)) => Ok(v as usize),
        Ok(Err(v)) => Err(v as usize),
    }
}

/// Unstable key-extracted sort for cold call sites.
#[inline]
pub fn sort_unstable_by_key<T, K: Ord, F: FnMut(&T) -> K>(slice: &mut [T], mut key: F) {
    sort_unstable_by(slice, &mut |a, b| key(a).cmp(&key(b)));
}
