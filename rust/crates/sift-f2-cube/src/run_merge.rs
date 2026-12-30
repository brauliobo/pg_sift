//! Packed `u64` min-heap k-way cursor merge helper for wide-scope `spill_merge`.
//!
//! Replaces O(fan) linear scans over `RawCursors::head` on every key with an
//! O(log fan) binary min-heap storing `(ord << 32) | run_idx`. Supports O(1)
//! `has_tie_at_root` for the `cnt == 1` fast path and in-place `replace_root`
//! (single sift-down instead of pop + push).

/// Min-heap of active `(ord, run_idx)` run heads packed as `((ord as u64) << 32) | (run_idx as u64)`.
#[derive(Debug, Default)]
pub struct RunMergeHeap {
    data: Vec<u64>,
}

impl RunMergeHeap {
    pub fn new() -> Self {
        Self { data: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            data: Vec::with_capacity(cap),
        }
    }

    #[inline]
    fn pack(ord: u32, run_idx: usize) -> u64 {
        (u64::from(ord) << 32) | u64::from(run_idx as u32)
    }

    #[inline]
    fn unpack(entry: u64) -> (u32, usize) {
        ((entry >> 32) as u32, (entry as u32) as usize)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.data.clear();
    }

    /// Pushes `(ord, run_idx)` if `ord != u32::MAX` (exhausted sentinel).
    #[inline]
    pub fn push(&mut self, ord: u32, run_idx: usize) {
        if ord == u32::MAX {
            return;
        }
        let val = Self::pack(ord, run_idx);
        let mut idx = self.data.len();
        self.data.push(val);
        while idx > 0 {
            let parent = (idx - 1) >> 1;
            let pv = self.data[parent];
            if val < pv {
                self.data[idx] = pv;
                idx = parent;
            } else {
                break;
            }
        }
        self.data[idx] = val;
    }

    /// Peeks the smallest `(ord, run_idx)` pair (ties broken by smallest `run_idx`).
    #[inline]
    pub fn peek_min(&self) -> Option<(u32, usize)> {
        self.data.first().copied().map(Self::unpack)
    }

    /// Peeks the smallest `ord` currently in the heap.
    #[inline]
    pub fn peek_ord(&self) -> Option<u32> {
        self.data.first().map(|&e| (e >> 32) as u32)
    }

    /// Returns `true` iff at least one other run in the heap shares the root's `ord`.
    /// O(1): any tie with the root must sit at child index 1 or 2.
    #[inline]
    pub fn has_tie_at_root(&self) -> bool {
        let Some(&root) = self.data.first() else {
            return false;
        };
        let ord = (root >> 32) as u32;
        if let Some(&c1) = self.data.get(1)
            && ((c1 >> 32) as u32) == ord
        {
            return true;
        }
        if let Some(&c2) = self.data.get(2)
            && ((c2 >> 32) as u32) == ord
        {
            return true;
        }
        false
    }

    /// Replaces the root with `(new_ord, run_idx)` in a single sift-down, or removes
    /// the root if `new_ord == u32::MAX`.
    #[inline]
    pub fn replace_root(&mut self, new_ord: u32, run_idx: usize) {
        if self.data.is_empty() {
            return;
        }
        if new_ord == u32::MAX {
            if let Some(last) = self.data.pop()
                && !self.data.is_empty()
            {
                self.sift_down(0, last);
            }
        } else {
            let val = Self::pack(new_ord, run_idx);
            self.sift_down(0, val);
        }
    }

    /// Pops the smallest `(ord, run_idx)` pair.
    #[inline]
    pub fn pop_min(&mut self) -> Option<(u32, usize)> {
        let top = self.data.first().copied()?;
        let last = self.data.pop()?;
        if !self.data.is_empty() {
            self.sift_down(0, last);
        }
        Some(Self::unpack(top))
    }

    /// Pops and returns `run_idx` iff the heap's minimum has `top_ord == ord`.
    #[inline]
    pub fn pop_if_ord(&mut self, ord: u32) -> Option<usize> {
        let top = self.data.first().copied()?;
        if ((top >> 32) as u32) == ord {
            let last = self.data.pop()?;
            if !self.data.is_empty() {
                self.sift_down(0, last);
            }
            Some((top as u32) as usize)
        } else {
            None
        }
    }

    #[inline]
    fn sift_down(&mut self, mut idx: usize, val: u64) {
        let len = self.data.len();
        let half = len >> 1;
        loop {
            if idx >= half {
                break;
            }
            let left = (idx << 1) + 1;
            let right = left + 1;
            let mut child = left;
            let mut cv = self.data[left];
            if right < len {
                let rv = self.data[right];
                if rv < cv {
                    child = right;
                    cv = rv;
                }
            }
            if cv < val {
                self.data[idx] = cv;
                idx = child;
            } else {
                break;
            }
        }
        self.data[idx] = val;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.data.len()
    }
}
