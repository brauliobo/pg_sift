//! Min-heap of run heads for the k-way merge of wide-scope spills.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;

/// Run heads ordered by `(ord, run_idx)`, packed as `(ord << 32) | run_idx`; `u32::MAX` marks an exhausted run.
#[derive(Debug, Default)]
pub struct RunMergeHeap {
    heads: BinaryHeap<Reverse<u64>>,
}

const fn pack(ord: u32, run_idx: usize) -> Reverse<u64> {
    Reverse(((ord as u64) << 32) | run_idx as u64)
}

const fn ord_of(head: Reverse<u64>) -> u32 {
    (head.0 >> 32) as u32
}

impl RunMergeHeap {
    pub fn with_capacity(cap: usize) -> Self {
        Self { heads: BinaryHeap::with_capacity(cap) }
    }

    pub fn clear(&mut self) {
        self.heads.clear();
    }

    #[inline]
    pub fn push(&mut self, ord: u32, run_idx: usize) {
        if ord != u32::MAX {
            self.heads.push(pack(ord, run_idx));
        }
    }

    #[inline]
    pub fn peek_min(&self) -> Option<(u32, usize)> {
        self.heads.peek().map(|&head| (ord_of(head), head.0 as u32 as usize))
    }

    /// Whether another run has the `ord` of the root: such a run is a child of the root.
    #[inline]
    pub fn has_tie_at_root(&self) -> bool {
        let heads = self.heads.as_slice();
        heads.iter().skip(1).take(2).any(|&child| ord_of(child) == ord_of(heads[0]))
    }

    /// Moves the run at the root on to `new_ord`, or takes it out when it is exhausted.
    #[inline]
    pub fn replace_root(&mut self, new_ord: u32, run_idx: usize) {
        let Some(mut root) = self.heads.peek_mut() else {
            return;
        };
        if new_ord == u32::MAX {
            PeekMut::pop(root);
        } else {
            *root = pack(new_ord, run_idx);
        }
    }
}
