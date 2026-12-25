//! Ordered group emission (`order.rs`) and bounded Top-K group heap (`topk.rs`).
//!
//! Mirrors `src/agg/group/order.{h,c}`, `src/agg/group/topk.{h,c}`, and `src/agg/group/cmp.{h,c}`.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::spec::{GroupRow, GroupVal, SortKeySpec, SortTarget};

/// Compares two [`GroupRow`]s according to `order_by` (supporting ASC/DESC and
/// NULLS FIRST/LAST with PostgreSQL float8 NaN total order).
pub fn cmp_group_rows(a: &GroupRow, b: &GroupRow, order_by: &[SortKeySpec]) -> Ordering {
    for spec in order_by {
        let ord = match spec.target {
            SortTarget::SetIdx => {
                let o = a.set_idx.cmp(&b.set_idx);
                if spec.desc { o.reverse() } else { o }
            }
            SortTarget::Key(idx) | SortTarget::Agg(idx) => {
                let (sa, sb) = if matches!(spec.target, SortTarget::Key(_)) {
                    (&a.keys, &b.keys)
                } else {
                    (&a.aggs, &b.aggs)
                };
                cmp_group_val(
                    sa.get(idx).unwrap_or(&GroupVal::Null),
                    sb.get(idx).unwrap_or(&GroupVal::Null),
                    spec.desc,
                    spec.nulls_first,
                )
            }
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

#[inline]
fn cmp_group_val(a: &GroupVal, b: &GroupVal, desc: bool, nulls_first: bool) -> Ordering {
    match (a.is_null(), b.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) => {
            if nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (false, true) => {
            if nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (false, false) => {
            let o = a.cmp_non_null(b);
            if desc { o.reverse() } else { o }
        }
    }
}

/// Sorts finalized group rows in place according to `order_by`.
pub fn sort_group_rows(rows: &mut [GroupRow], order_by: &[SortKeySpec]) {
    if order_by.is_empty() {
        return;
    }
    rows.sort_by(|a, b| cmp_group_rows(a, b, order_by));
}

#[derive(Clone, Debug)]
struct HeapEntry {
    row: GroupRow,
    order_by: Vec<SortKeySpec>,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        cmp_group_rows(&self.row, &other.row, &self.order_by) == Ordering::Equal
    }
}

impl Eq for HeapEntry {}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Max-heap on `order_by` so `peek()` is the worst retained element (evicted first).
        cmp_group_rows(&self.row, &other.row, &self.order_by)
    }
}

/// Bounded O(N log K) Top-K group collector (`SiftAggTopK` in `src/agg/group/topk.c`).
#[derive(Clone, Debug)]
pub struct TopKGroups {
    k: usize,
    order_by: Vec<SortKeySpec>,
    heap: BinaryHeap<HeapEntry>,
}

impl TopKGroups {
    pub fn new(k: usize, order_by: Vec<SortKeySpec>) -> Self {
        Self {
            k,
            order_by,
            heap: BinaryHeap::with_capacity(k.saturating_add(1)),
        }
    }

    pub fn push(&mut self, row: GroupRow) {
        if self.k == 0 {
            return;
        }
        if self.heap.len() < self.k {
            self.heap.push(HeapEntry {
                row,
                order_by: self.order_by.clone(),
            });
            return;
        }
        if let Some(worst) = self.heap.peek()
            && cmp_group_rows(&row, &worst.row, &self.order_by) == Ordering::Less
        {
            self.heap.pop();
            self.heap.push(HeapEntry {
                row,
                order_by: self.order_by.clone(),
            });
        }
    }

    /// Returns the Top-K winning groups sorted in `order_by` order.
    pub fn into_sorted_vec(self) -> Vec<GroupRow> {
        let mut out: Vec<GroupRow> = self.heap.into_iter().map(|e| e.row).collect();
        sort_group_rows(&mut out, &self.order_by);
        out
    }
}
