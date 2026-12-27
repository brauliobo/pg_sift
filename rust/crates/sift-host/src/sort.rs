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

/// Unstable key-extracted sort for cold call sites.
#[inline]
pub fn sort_unstable_by_key<T, K: Ord, F: FnMut(&T) -> K>(slice: &mut [T], mut key: F) {
    sort_unstable_by(slice, &mut |a, b| key(a).cmp(&key(b)));
}
