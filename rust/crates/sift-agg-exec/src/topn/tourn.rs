//! Zone-pruned Top-N winner tournament (`SiftTournament`) with `WITH TIES`,
//! `OFFSET`, and multi-key `ASC`/`DESC` + `NULLS FIRST`/`NULLS LAST`.
//!
//! Mirrors `src/agg/topn/tourn.h` and `src/agg/topn/tourn.c`.

use core::cmp::Ordering;
use core::mem::size_of;
use std::collections::BinaryHeap;

pub const TOURN_MAX_KEYS: usize = 4;
pub const TOURN_MAX_K: usize = 100_000;
pub const TOURN_NO_TIE: u8 = 3;

/// Converts `f64` to order-preserving `i64` matching PostgreSQL (`-Inf < x < +Inf < NaN`, `-0.0 == +0.0`).
#[inline]
pub fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let norm = if d == 0.0 { 0.0 } else { d };
    let s = norm.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

/// Unit kind in the zone-pruned scheduler priority queue (`SiftTournKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum TournUnitKind {
    #[default]
    L0Slab = 0,
    Partition = 1,
    Part = 2,
    Granule = 3,
    KeyFrontier = 4,
}

/// Sort direction and NULL placement for one Top-N key (`SiftTournKey`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TournKeyOrder {
    pub desc: bool,
    pub nulls_first: bool,
}

impl TournKeyOrder {
    pub const fn asc() -> Self {
        Self {
            desc: false,
            nulls_first: false,
        }
    }

    pub const fn desc() -> Self {
        Self {
            desc: true,
            nulls_first: true,
        }
    }
}

/// Zone-map summary for one key column inside a schedulable unit (`SiftTournBound`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TournBound {
    pub known: bool,
    pub has_null: bool,
    pub all_null: bool,
    pub min: i64,
    pub max: i64,
}

impl TournBound {
    pub const fn range(min: i64, max: i64) -> Self {
        Self {
            known: true,
            has_null: false,
            all_null: false,
            min,
            max,
        }
    }

    pub const fn unknown() -> Self {
        Self {
            known: false,
            has_null: true,
            all_null: false,
            min: i64::MIN,
            max: i64::MAX,
        }
    }
}

/// Specification of a [`SiftTournament`] (`SiftTournSpec`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SiftTournSpec {
    pub nkeys: u8,
    pub keys: [TournKeyOrder; TOURN_MAX_KEYS],
    pub offset: u64,
    pub limit: u64,
    pub with_ties: bool,
}

impl SiftTournSpec {
    pub fn new(keys: &[TournKeyOrder], offset: u64, limit: u64, with_ties: bool) -> Self {
        let mut arr = [TournKeyOrder::default(); TOURN_MAX_KEYS];
        let n = keys.len().min(TOURN_MAX_KEYS);
        arr[..n].copy_from_slice(&keys[..n]);
        Self {
            nkeys: n as u8,
            keys: arr,
            offset,
            limit,
            with_ties,
        }
    }

    #[inline]
    pub const fn keep_count(&self) -> usize {
        self.offset.saturating_add(self.limit) as usize
    }
}

/// Exact 32-byte scheduler token matching `SiftTopNSchedTok`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TopNSchedTok {
    pub best_val: i64,
    pub best_tie: i64,
    pub part_slot: u32,
    pub local_g: u32,
    pub part_idx: u32,
    pub kind: u8,
    pub null_prio: u8,
    pub tie_prio: u8,
    pub _pad: u8,
}

const _: () = {
    assert!(size_of::<TopNSchedTok>() == 32);
};

/// One candidate/winner row tracked by [`SiftTournament`] (`SiftTopNWinRow`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TopNWinRow {
    pub key: [i64; TOURN_MAX_KEYS],
    pub tid: u64,
    pub part_slot: u32,
    pub local_g: u16,
    pub row_ord: u16,
    /// Bit `k` set => `key[k]` is SQL `NULL`.
    pub nulls: u8,
}

impl TopNWinRow {
    pub fn new(keys: &[Option<i64>], tid: u64) -> Self {
        let mut row = Self {
            tid,
            ..Self::default()
        };
        for (i, k) in keys.iter().take(TOURN_MAX_KEYS).enumerate() {
            match k {
                Some(v) => row.key[i] = *v,
                None => row.nulls |= 1u8 << i,
            }
        }
        row
    }

    #[inline]
    pub const fn is_null(&self, idx: usize) -> bool {
        ((self.nulls >> idx) & 1) != 0
    }
}

/// Telemetry counters collected by [`SiftTournament`] (`SiftTournStats`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftTournStats {
    pub frontier_pushes: u64,
    pub frontier_pops: u64,
    pub partitions_pruned: u64,
    pub parts_pruned: u64,
    pub granules_pruned: u64,
    pub granules_scanned: u64,
    pub rows_offered: u64,
    pub rows_pruned: u64,
    pub ties_retained: u64,
    pub early_terminated: bool,
}

/// Compares two rows strictly on their `ORDER BY` keys (ignoring `tid`).
pub fn cmp_win_keys(spec: &SiftTournSpec, a: &TopNWinRow, b: &TopNWinRow) -> Ordering {
    let nk = usize::from(spec.nkeys).min(TOURN_MAX_KEYS);
    for k in 0..nk {
        let ord = cmp_one_key(spec.keys[k], a.key[k], a.is_null(k), b.key[k], b.is_null(k));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

#[inline]
fn cmp_one_key(ord: TournKeyOrder, av: i64, an: bool, bv: i64, bn: bool) -> Ordering {
    crate::step::cmp_nullable_order(an, bn, ord.nulls_first, ord.desc, || av.cmp(&bv))
}

#[derive(Clone, Copy, Debug)]
struct WinnerItem {
    spec: SiftTournSpec,
    row: TopNWinRow,
}

impl PartialEq for WinnerItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for WinnerItem {}

impl PartialOrd for WinnerItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WinnerItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Max-heap on ORDER BY order so `peek()` is the WORST retained row (theta).
        cmp_win_keys(&self.spec, &self.row, &other.row)
            .then_with(|| self.row.tid.cmp(&other.row.tid))
    }
}

#[derive(Clone, Copy, Debug)]
struct SchedItem {
    k0: TournKeyOrder,
    tok: TopNSchedTok,
}

impl PartialEq for SchedItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SchedItem {}

impl PartialOrd for SchedItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SchedItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Higher priority popped first:
        // 1. L0 slabs always first (tighten theta before expanding parts)
        let a_l0 = self.tok.kind == TournUnitKind::L0Slab as u8;
        let b_l0 = other.tok.kind == TournUnitKind::L0Slab as u8;
        a_l0.cmp(&b_l0)
            // 2. Higher null_prio first (2 = NULLS FIRST possible, 1 = non-null, 0 = only NULLS LAST)
            .then_with(|| self.tok.null_prio.cmp(&other.tok.null_prio))
            // 3. Better leading key value first
            .then_with(|| {
                if self.k0.desc {
                    self.tok.best_val.cmp(&other.tok.best_val)
                } else {
                    other.tok.best_val.cmp(&self.tok.best_val)
                }
            })
    }
}

/// Zone-pruned Top-N winner tournament (`SiftTournament`).
#[derive(Clone, Debug)]
pub struct SiftTournament {
    spec: SiftTournSpec,
    keep: usize,
    frontier: BinaryHeap<SchedItem>,
    winners: BinaryHeap<WinnerItem>,
    /// Extra rows tying the `keep`-th boundary when `spec.with_ties` is true.
    ties: Vec<TopNWinRow>,
    stats: SiftTournStats,
}

impl SiftTournament {
    pub fn new(spec: SiftTournSpec) -> Self {
        let keep = spec.keep_count();
        Self {
            spec,
            keep,
            frontier: BinaryHeap::new(),
            winners: BinaryHeap::with_capacity(keep.min(4096).saturating_add(1)),
            ties: Vec::new(),
            stats: SiftTournStats::default(),
        }
    }

    #[inline]
    pub const fn spec(&self) -> SiftTournSpec {
        self.spec
    }

    #[inline]
    pub const fn stats(&self) -> SiftTournStats {
        self.stats
    }

    /// Returns the worst retained leading key `(key0, is_null0)` once `keep` rows are held.
    pub fn theta(&self) -> Option<(i64, bool)> {
        if self.keep == 0 || self.winners.len() < self.keep {
            return None;
        }
        let w = self.winners.peek()?;
        Some((w.row.key[0], w.row.is_null(0)))
    }

    /// Checks whether a unit with leading bound `k0` can beat (or tie, if `with_ties`) `theta`.
    pub fn unit_can_win(&self, k0: TournBound) -> bool {
        if self.keep == 0 {
            return false;
        }
        let Some((theta_val, theta_null)) = self.theta() else {
            return true;
        };
        if !k0.known {
            return true;
        }
        let ord = self.spec.keys[0];
        let best_is_null = (ord.nulls_first && k0.has_null) || k0.all_null;
        let best_val = if ord.desc { k0.max } else { k0.min };
        let cmp = cmp_one_key(ord, best_val, best_is_null, theta_val, theta_null);
        match cmp {
            Ordering::Less => true,
            Ordering::Equal => self.spec.with_ties || self.spec.nkeys > 1,
            Ordering::Greater => false,
        }
    }

    /// Schedules a zone-bounded unit if it can still beat `theta`; otherwise prunes it.
    pub fn push_unit(
        &mut self,
        kind: TournUnitKind,
        part_slot: u32,
        local_g: u32,
        part_idx: u32,
        k0: TournBound,
        k1: Option<TournBound>,
    ) -> bool {
        if !self.unit_can_win(k0) {
            match kind {
                TournUnitKind::Partition => self.stats.partitions_pruned += 1,
                TournUnitKind::Part => self.stats.parts_pruned += 1,
                TournUnitKind::Granule | TournUnitKind::KeyFrontier | TournUnitKind::L0Slab => {
                    self.stats.granules_pruned += 1;
                }
            }
            return false;
        }

        let ord0 = self.spec.keys[0];
        let (null_prio, best_val) = if !k0.known {
            (2u8, if ord0.desc { i64::MAX } else { i64::MIN })
        } else if ord0.nulls_first && k0.has_null {
            (2u8, 0)
        } else if k0.all_null {
            (0u8, 0)
        } else {
            (1u8, if ord0.desc { k0.max } else { k0.min })
        };

        let (tie_prio, best_tie) = match k1 {
            Some(b1) if b1.known && self.spec.nkeys > 1 => {
                let ord1 = self.spec.keys[1];
                if ord1.nulls_first && b1.has_null {
                    (2u8, 0)
                } else if b1.all_null {
                    (0u8, 0)
                } else {
                    (1u8, if ord1.desc { b1.max } else { b1.min })
                }
            }
            _ => (TOURN_NO_TIE, 0),
        };

        let tok = TopNSchedTok {
            best_val,
            best_tie,
            part_slot,
            local_g,
            part_idx,
            kind: kind as u8,
            null_prio,
            tie_prio,
            _pad: 0,
        };
        self.frontier.push(SchedItem { k0: ord0, tok });
        self.stats.frontier_pushes += 1;
        true
    }

    /// Pops the best remaining unit that can still beat `theta`; returns `None` on early stop.
    pub fn pop_unit(&mut self) -> Option<TopNSchedTok> {
        while let Some(item) = self.frontier.pop() {
            self.stats.frontier_pops += 1;
            let bound = if item.tok.null_prio == 2 && item.tok.kind != TournUnitKind::L0Slab as u8 {
                TournBound {
                    known: true,
                    has_null: true,
                    all_null: false,
                    min: item.tok.best_val,
                    max: item.tok.best_val,
                }
            } else if item.tok.null_prio == 0 {
                TournBound {
                    known: true,
                    has_null: true,
                    all_null: true,
                    min: 0,
                    max: 0,
                }
            } else {
                TournBound::range(item.tok.best_val, item.tok.best_val)
            };
            if item.tok.kind == TournUnitKind::L0Slab as u8 || self.unit_can_win(bound) {
                if item.tok.kind == TournUnitKind::Granule as u8
                    || item.tok.kind == TournUnitKind::KeyFrontier as u8
                {
                    self.stats.granules_scanned += 1;
                }
                return Some(item.tok);
            }
            self.stats.early_terminated = true;
            self.stats.granules_pruned += 1;
        }
        None
    }

    /// Offers a candidate row to the winner heap. Returns `true` if retained (winner or tie).
    pub fn offer(&mut self, row: TopNWinRow) -> bool {
        self.stats.rows_offered += 1;
        if self.keep == 0 {
            self.stats.rows_pruned += 1;
            return false;
        }
        if self.winners.len() < self.keep {
            self.winners.push(WinnerItem {
                spec: self.spec,
                row,
            });
            return true;
        }

        let Some(worst) = self.winners.peek() else {
            return false;
        };
        let worst_row = worst.row;
        match cmp_win_keys(&self.spec, &row, &worst_row) {
            Ordering::Less => {
                let evicted = self.winners.pop();
                self.winners.push(WinnerItem {
                    spec: self.spec,
                    row,
                });
                if self.spec.with_ties
                    && let Some(new_worst) = self.winners.peek()
                {
                    let new_worst_row = new_worst.row;
                    // Discard ties that are now strictly worse than the new boundary.
                    self.ties
                        .retain(|t| cmp_win_keys(&self.spec, t, &new_worst_row) == Ordering::Equal);
                    if let Some(ev) = evicted
                        && cmp_win_keys(&self.spec, &ev.row, &new_worst_row) == Ordering::Equal
                    {
                        self.ties.push(ev.row);
                    }
                }
                true
            }
            Ordering::Equal if self.spec.with_ties => {
                self.ties.push(row);
                self.stats.ties_retained += 1;
                true
            }
            Ordering::Equal | Ordering::Greater => {
                self.stats.rows_pruned += 1;
                false
            }
        }
    }

    /// Merges all winners and ties from another parallel worker's tournament into `self`.
    pub fn merge_from(&mut self, other: &Self) {
        for item in &other.winners {
            let _ = self.offer(item.row);
        }
        for &tie in &other.ties {
            let _ = self.offer(tie);
        }
    }

    /// Finalizes the tournament, returning rows in exact `ORDER BY` order past `offset`,
    /// bounded by `limit` (plus all rows tying the last emitted row if `with_ties` is set).
    pub fn finish(&mut self) -> Vec<TopNWinRow> {
        let mut all: Vec<TopNWinRow> = self.winners.drain().map(|w| w.row).collect();
        if self.spec.with_ties {
            all.append(&mut self.ties);
        }
        all.sort_by(|a, b| cmp_win_keys(&self.spec, a, b).then_with(|| a.tid.cmp(&b.tid)));

        let off = self.spec.offset as usize;
        if off >= all.len() || self.spec.limit == 0 {
            return Vec::new();
        }
        let lim = self.spec.limit as usize;
        let end = off.saturating_add(lim).min(all.len());
        if !self.spec.with_ties || end >= all.len() {
            return all[off..end].to_vec();
        }
        let last = all[end - 1];
        let mut final_end = end;
        while final_end < all.len()
            && cmp_win_keys(&self.spec, &all[final_end], &last) == Ordering::Equal
        {
            final_end += 1;
        }
        all[off..final_end].to_vec()
    }
}
