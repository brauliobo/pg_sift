//! 4 intrusive binary heaps (`evict`, `ready_max[hot/cold]`, `ready_age[hot/cold]`, `delay`),
//! `(db, rel)` lookup lists, and per-database directory (`src/core/maint/sched_index.c`).

/// Which of the 4 intrusive binary heaps is being ordered (`HeapKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HeapKind {
    /// Min-score (tie-break newest `enqueued_at`) for O(1) eviction victim lookup.
    Evict,
    /// Max-score (tie-break oldest `enqueued_at`) for O(log N) priority picking.
    ReadyMax,
    /// Oldest `enqueued_at` for O(log N) `PickMode::Fair` anti-starvation picking.
    ReadyAge,
    /// Earliest `not_before` for O(log N) delayed/backed-off slot promotion.
    Delay,
}

/// Slot metadata interface shared by `MaintSlot` and the C-ABI `CMaintSlot` bridge.
pub trait HeapSlot {
    fn heap_key(&self) -> (u32, i64, i64);
    fn set_heap_pos(&mut self, kind: HeapKind, pos: u16);
}

/// Comparator for the 4 intrusive heaps matching `heap_cmp` in `sched_pick.h`.
#[inline]
pub fn heap_cmp_slot<T: HeapSlot>(slots: &[T], kind: HeapKind, a: u16, b: u16) -> bool {
    let (a_score, a_enq, a_nb) = slots[a as usize].heap_key();
    let (b_score, b_enq, b_nb) = slots[b as usize].heap_key();
    match kind {
        HeapKind::Evict => {
            if a_score != b_score {
                a_score < b_score
            } else if a_enq != b_enq {
                a_enq > b_enq
            } else {
                a < b
            }
        }
        HeapKind::ReadyMax => {
            if a_score != b_score {
                a_score > b_score
            } else if a_enq != b_enq {
                a_enq < b_enq
            } else {
                a < b
            }
        }
        HeapKind::ReadyAge => {
            if a_enq != b_enq {
                a_enq < b_enq
            } else {
                a < b
            }
        }
        HeapKind::Delay => {
            if a_nb != b_nb {
                a_nb < b_nb
            } else {
                a < b
            }
        }
    }
}

/// Generic intrusive heap sift-up over any [`HeapSlot`] slice.
pub(crate) fn heap_sift_up<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    mut pos: usize,
) {
    let slot_idx = heap[pos];
    while pos > 0 {
        let parent = (pos - 1) >> 1;
        if !heap_cmp_slot(slots, kind, slot_idx, heap[parent]) {
            break;
        }
        heap[pos] = heap[parent];
        slots[heap[pos] as usize].set_heap_pos(kind, pos as u16);
        pos = parent;
    }
    heap[pos] = slot_idx;
    slots[slot_idx as usize].set_heap_pos(kind, pos as u16);
}

/// Generic intrusive heap sift-down over any [`HeapSlot`] slice.
pub(crate) fn heap_sift_down<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    n: usize,
    mut pos: usize,
) {
    let slot_idx = heap[pos];
    loop {
        let left = (pos << 1) + 1;
        let right = left + 1;
        let mut best = pos;
        if left < n && heap_cmp_slot(slots, kind, heap[left], slot_idx) {
            best = left;
        }
        if right < n {
            let cmp_against = if best == pos { slot_idx } else { heap[best] };
            if heap_cmp_slot(slots, kind, heap[right], cmp_against) {
                best = right;
            }
        }
        if best == pos {
            break;
        }
        heap[pos] = heap[best];
        slots[heap[pos] as usize].set_heap_pos(kind, pos as u16);
        pos = best;
    }
    heap[pos] = slot_idx;
    slots[slot_idx as usize].set_heap_pos(kind, pos as u16);
}

/// Push `slot_idx` into a fixed-backing-array intrusive heap (`len` updated in place).
pub fn heap_push_slice<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    len: &mut u32,
    slot_idx: u16,
) {
    let pos = *len as usize;
    *len += 1;
    heap[pos] = slot_idx;
    heap_sift_up(slots, kind, heap, pos);
}

/// Remove element at `pos` from a fixed-backing-array intrusive heap (`len` updated in place).
pub fn heap_remove_slice<T: HeapSlot>(
    slots: &mut [T],
    kind: HeapKind,
    heap: &mut [u16],
    len: &mut u32,
    pos: usize,
) {
    *len -= 1;
    let last = *len as usize;
    if pos == last {
        return;
    }
    heap[pos] = heap[last];
    slots[heap[pos] as usize].set_heap_pos(kind, pos as u16);
    if pos > 0 && heap_cmp_slot(slots, kind, heap[pos], heap[(pos - 1) >> 1]) {
        heap_sift_up(slots, kind, heap, pos);
    } else {
        heap_sift_down(slots, kind, heap, last, pos);
    }
}

/// Generic frontier binary-heap sift-down after popping root.
#[inline]
pub fn frontier_sift_down_by<F>(pos: &mut [usize], len: usize, last: usize, cmp: F)
where
    F: Fn(usize, usize) -> bool,
{
    let mut k = 0usize;
    loop {
        let l = (k << 1) + 1;
        let r = l + 1;
        let mut best = k;
        if l < len && cmp(pos[l], last) {
            best = l;
        }
        if r < len {
            let cmp_idx = if best == k { last } else { pos[best] };
            if cmp(pos[r], cmp_idx) {
                best = r;
            }
        }
        if best == k {
            break;
        }
        pos[k] = pos[best];
        k = best;
    }
    pos[k] = last;
}
