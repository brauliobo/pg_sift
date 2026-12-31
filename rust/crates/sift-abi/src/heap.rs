//! Binary heaps over slices. `before(a, b)` tells that `a` belongs above `b`; equal entries stay where they are.

use core::convert::Infallible;

/// Moves the entry at `at` down to its place. A failed comparison leaves every entry in the slice.
#[inline]
pub fn try_sift_down<T, E>(
    heap: &mut [T],
    mut at: usize,
    mut before: impl FnMut(&T, &T) -> Result<bool, E>,
) -> Result<(), E> {
    loop {
        let left = 2 * at + 1;
        if left >= heap.len() {
            return Ok(());
        }
        let right = left + 1;
        let child = if right < heap.len() && before(&heap[right], &heap[left])? { right } else { left };
        if !before(&heap[child], &heap[at])? {
            return Ok(());
        }
        heap.swap(at, child);
        at = child;
    }
}

/// Moves the last entry, which was just added, up to its place.
#[inline]
pub fn try_sift_up<T, E>(heap: &mut [T], mut before: impl FnMut(&T, &T) -> Result<bool, E>) -> Result<(), E> {
    let mut at = heap.len().saturating_sub(1);
    while at > 0 {
        let parent = (at - 1) / 2;
        if !before(&heap[at], &heap[parent])? {
            break;
        }
        heap.swap(at, parent);
        at = parent;
    }
    Ok(())
}

#[inline]
pub fn try_heapify<T, E>(heap: &mut [T], mut before: impl FnMut(&T, &T) -> Result<bool, E>) -> Result<(), E> {
    (0..heap.len() / 2).rev().try_for_each(|at| try_sift_down(heap, at, &mut before))
}

/// Sorts a heap in place; the entry that was on top comes last.
#[inline]
pub fn try_sort_heap<T, E>(heap: &mut [T], mut before: impl FnMut(&T, &T) -> Result<bool, E>) -> Result<(), E> {
    (1..heap.len()).rev().try_for_each(|end| {
        heap.swap(0, end);
        try_sift_down(&mut heap[..end], 0, &mut before)
    })
}

#[inline]
fn sure<T>(mut before: impl FnMut(&T, &T) -> bool) -> impl FnMut(&T, &T) -> Result<bool, Infallible> {
    move |a, b| Ok(before(a, b))
}

#[inline]
pub fn sift_down<T>(heap: &mut [T], at: usize, before: impl FnMut(&T, &T) -> bool) {
    let Ok(()) = try_sift_down(heap, at, sure(before));
}

#[inline]
pub fn sift_up<T>(heap: &mut [T], before: impl FnMut(&T, &T) -> bool) {
    let Ok(()) = try_sift_up(heap, sure(before));
}

#[inline]
pub fn heapify<T>(heap: &mut [T], before: impl FnMut(&T, &T) -> bool) {
    let Ok(()) = try_heapify(heap, sure(before));
}

#[inline]
pub fn sort_heap<T>(heap: &mut [T], before: impl FnMut(&T, &T) -> bool) {
    let Ok(()) = try_sort_heap(heap, sure(before));
}
