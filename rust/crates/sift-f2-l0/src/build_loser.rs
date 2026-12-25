//! Cache-resident Knuth `LoserTree` (`K <= 64`) for K-way merge over sorted runs
//! matching `src/col/f2/build/loser.c`.

use core::cmp::Ordering;

use crate::rowbuf::{PartSpec, RowBuf};

/// Maximum fan-in for one staged merge pass (`SIFT_STAGE_FANIN_CAP`).
pub const SIFT_STAGE_FANIN_CAP: usize = 64;

/// Cursor interface consumed by [`LoserTree`].
pub trait MergeCursor {
    fn is_done(&self) -> bool;
    /// Inline 16-byte big-endian key prefix `(key_hi, key_lo)`.
    fn key_prefix(&self) -> (u64, u64);
    /// Optional time/compaction epoch bucket (0 when unused).
    fn epoch(&self) -> i64 {
        0
    }
    /// Full tie-break comparison when `(epoch, key_hi, key_lo)` are equal.
    fn cmp_tail(&self, other: &Self) -> Ordering;
    /// Advances to the next row, returning `true` if a row remains.
    fn advance(&mut self) -> bool;
}

#[derive(Copy, Clone, Debug)]
struct LoserNode {
    cursor_idx: Option<usize>,
    epoch: i64,
    key_hi: u64,
    key_lo: u64,
}

impl LoserNode {
    const SENTINEL: Self = Self {
        cursor_idx: None,
        epoch: i64::MAX,
        key_hi: u64::MAX,
        key_lo: u64::MAX,
    };
}

/// Cache-resident Knuth loser tree over `K` sorted `MergeCursor`s.
#[derive(Debug)]
pub struct LoserTree<C: MergeCursor> {
    cursors: Vec<C>,
    k_pow2: usize,
    tree: Vec<LoserNode>,
}

impl<C: MergeCursor> LoserTree<C> {
    pub fn new(cursors: Vec<C>) -> Self {
        let k = cursors.len();
        let k_pow2 = k.max(1).next_power_of_two();
        let mut lt = Self {
            cursors,
            k_pow2,
            tree: vec![LoserNode::SENTINEL; k_pow2],
        };
        let mut win = vec![LoserNode::SENTINEL; 2 * k_pow2];
        for i in 0..k_pow2 {
            win[k_pow2 + i] = if i < k {
                lt.node_for(i)
            } else {
                LoserNode::SENTINEL
            };
        }
        for p in (1..k_pow2).rev() {
            let l = win[2 * p];
            let r = win[2 * p + 1];
            if lt.cmp_nodes(&l, &r) != Ordering::Greater {
                win[p] = l;
                lt.tree[p] = r;
            } else {
                win[p] = r;
                lt.tree[p] = l;
            }
        }
        lt.tree[0] = win[1];
        lt
    }

    #[inline]
    fn node_for(&self, idx: usize) -> LoserNode {
        let cur = &self.cursors[idx];
        if cur.is_done() {
            return LoserNode::SENTINEL;
        }
        let (key_hi, key_lo) = cur.key_prefix();
        LoserNode {
            cursor_idx: Some(idx),
            epoch: cur.epoch(),
            key_hi,
            key_lo,
        }
    }

    #[inline]
    fn cmp_nodes(&self, a: &LoserNode, b: &LoserNode) -> Ordering {
        match (a.cursor_idx, b.cursor_idx) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(ai), Some(bi)) => a
                .epoch
                .cmp(&b.epoch)
                .then_with(|| a.key_hi.cmp(&b.key_hi))
                .then_with(|| a.key_lo.cmp(&b.key_lo))
                .then_with(|| self.cursors[ai].cmp_tail(&self.cursors[bi])),
        }
    }

    fn replay_from_leaf(&mut self, mut cand: LoserNode, leaf_idx: usize) {
        let mut p = (self.k_pow2 + leaf_idx) >> 1;
        while p >= 1 {
            if self.cmp_nodes(&cand, &self.tree[p]) == Ordering::Greater {
                core::mem::swap(&mut cand, &mut self.tree[p]);
            }
            p >>= 1;
        }
        self.tree[0] = cand;
    }

    /// Returns the index and immutable reference to the current winning cursor, or `None`
    /// when all cursors are exhausted (`sift_loser_tree_winner`).
    #[inline]
    pub fn winner(&self) -> Option<(usize, &C)> {
        let idx = self.tree[0].cursor_idx?;
        Some((idx, &self.cursors[idx]))
    }

    /// Advances the current winner and replays its path up the tree (`sift_loser_tree_advance`).
    /// Returns `Some(idx)` if cursor `idx` just became exhausted.
    pub fn advance(&mut self) -> Option<usize> {
        let idx = self.tree[0].cursor_idx?;
        let mut exhausted = None;
        let cand = if self.cursors[idx].advance() {
            self.node_for(idx)
        } else {
            exhausted = Some(idx);
            LoserNode::SENTINEL
        };
        self.replay_from_leaf(cand, idx);
        exhausted
    }

    #[inline]
    pub fn cursor(&self, idx: usize) -> &C {
        &self.cursors[idx]
    }
}

/// Ready-to-use `MergeCursor` over a sorted `RowBuf`.
#[derive(Clone, Debug)]
pub struct RowBufCursor<'a> {
    pub rb: &'a RowBuf,
    pub spec: &'a PartSpec,
    pub pos: usize,
    pub epoch_stride: Option<i64>,
}

impl<'a> RowBufCursor<'a> {
    pub fn new(rb: &'a RowBuf, spec: &'a PartSpec) -> Self {
        Self {
            rb,
            spec,
            pos: 0,
            epoch_stride: None,
        }
    }

    pub fn with_epoch_stride(mut self, stride: i64) -> Self {
        self.epoch_stride = (stride > 0).then_some(stride);
        self
    }
}

impl MergeCursor for RowBufCursor<'_> {
    #[inline]
    fn is_done(&self) -> bool {
        self.pos >= self.rb.len()
    }

    #[inline]
    fn key_prefix(&self) -> (u64, u64) {
        self.rb.keys[self.pos].prefix_u64s()
    }

    #[inline]
    fn epoch(&self) -> i64 {
        let (Some(stride), Some(tc)) = (self.epoch_stride, self.spec.time_col) else {
            return 0;
        };
        if self.rb.cols[tc].isnull[self.pos] {
            return i64::MAX;
        }
        let cell = self.rb.cell(tc, self.pos);
        cell.i.div_euclid(stride)
    }

    fn cmp_tail(&self, other: &Self) -> Ordering {
        for (k, &col_u16) in self.spec.sort_cols.iter().enumerate() {
            let c = usize::from(col_u16);
            let a = self.rb.cell(c, self.pos);
            let b = other.rb.cell(c, other.pos);
            let flags = self.spec.sort_flags.get(k).copied().unwrap_or(0);
            let ord = if a.isnull || b.isnull {
                if a.isnull == b.isnull {
                    Ordering::Equal
                } else {
                    let base = if a.isnull {
                        Ordering::Greater
                    } else {
                        Ordering::Less
                    };
                    if (flags & (crate::wire::SIFT_KEY_NULLS_FIRST as u8)) != 0 {
                        base.reverse()
                    } else {
                        base
                    }
                }
            } else {
                let base = match self.rb.kinds[c] {
                    sift_granule::ColKind::Int => a.i.cmp(&b.i),
                    sift_granule::ColKind::F8 => crate::rowbuf::cmp_f8(a.f, b.f),
                    sift_granule::ColKind::Str => a.s.cmp(&b.s),
                };
                if (flags & (crate::wire::SIFT_KEY_DESC as u8)) != 0 {
                    base.reverse()
                } else {
                    base
                }
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        self.rb.tid[self.pos].cmp(&other.rb.tid[other.pos])
    }

    #[inline]
    fn advance(&mut self) -> bool {
        if self.pos < self.rb.len() {
            self.pos += 1;
        }
        self.pos < self.rb.len()
    }
}
