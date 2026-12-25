//! Safe state machines and algorithms migrated from `src/col/f2/scope/cur.c`,
//! `src/col/f2/scope/bridge.c`, `src/col/f2/scope/am.c`, and `src/col/scope/decl.c`.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use crate::over_exec::overlay_row_cap;

/// SplitMix64 DV signature hash (`part_dv_sig` in `bridge.c`).
#[inline]
pub const fn part_dv_signature(
    part_gen: u64,
    dv_blk: u32,
    stream_len: u32,
    dv_gen: u64,
    ndead: u64,
) -> u64 {
    let mut h = part_gen ^ 0x9e37_79b9_7f4a_7c15u64;
    h ^= ((dv_blk as u64) << 32) | (stream_len as u64);
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9u64);
    h ^= dv_gen ^ ndead.wrapping_mul(0x94d0_49bb_1331_11ebu64);
    h ^ (h >> 31)
}

/// Checks if `[start, start + nblocks)` overlaps any `(ext_start, ext_nblocks)` extent.
#[inline]
pub fn extents_overlap_range(extents: &[(u32, u32)], start: u32, nblocks: u32) -> bool {
    let s = u64::from(start);
    let end = s + u64::from(nblocks);
    extents.iter().any(|&(es, en)| {
        let es64 = u64::from(es);
        s < es64 + u64::from(en) && es64 < end
    })
}

/// Propagates `named` flags across up to `max_hops` bridge-entry hops (`sift_f2s_bridge_prune`).
pub fn propagate_bridge_named(
    old_gens: &[&[u64]],
    new_gens: &[&[u64]],
    named: &mut [bool],
    max_hops: usize,
) {
    let n = named.len().min(old_gens.len()).min(new_gens.len());
    for _hop in 1..max_hops {
        for i in 0..n {
            if !named[i] {
                continue;
            }
            for &ng in new_gens[i] {
                for k in 0..n {
                    if !named[k] && old_gens[k].contains(&ng) {
                        named[k] = true;
                    }
                }
            }
        }
    }
}

/// Tracks active bridge-build holds with subtransaction commit/abort semantics (`bridge.c`).
#[derive(Debug, Default)]
pub struct BridgeHoldStack {
    holds: Vec<BridgeHold>,
    cap: usize,
}

#[derive(Copy, Clone, Debug)]
struct BridgeHold {
    slot: i32,
    deferred: bool,
    subxid: u32,
}

impl BridgeHoldStack {
    pub fn new(cap: usize) -> Self {
        Self {
            holds: Vec::new(),
            cap,
        }
    }

    pub fn has_room(&self) -> bool {
        self.holds.len() < self.cap
    }

    pub fn push(&mut self, slot: i32) {
        self.holds.push(BridgeHold {
            slot,
            deferred: false,
            subxid: 0,
        });
    }

    pub fn defer(&mut self, slot: i32, subxid: u32) {
        for h in &mut self.holds {
            if h.slot == slot {
                h.deferred = true;
                h.subxid = subxid;
                return;
            }
        }
    }

    pub fn remove(&mut self, slot: i32) {
        if let Some(pos) = self.holds.iter().rposition(|h| h.slot == slot) {
            self.holds.swap_remove(pos);
        }
    }

    pub fn drain_all(&mut self) -> Vec<i32> {
        let mut out = Vec::with_capacity(self.holds.len());
        while let Some(h) = self.holds.pop() {
            out.push(h.slot);
        }
        out
    }

    /// Handles subxact commit (`is_abort = false`) or abort (`is_abort = true`).
    /// Returns slot numbers to release (non-empty only on abort).
    pub fn on_subxact(&mut self, is_abort: bool, my_subid: u32, parent_subid: u32) -> Vec<i32> {
        let mut released = Vec::new();
        let mut i = self.holds.len();
        while i > 0 {
            i -= 1;
            if !self.holds[i].deferred || self.holds[i].subxid != my_subid {
                continue;
            }
            if is_abort {
                let h = self.holds.swap_remove(i);
                released.push(h.slot);
            } else {
                self.holds[i].subxid = parent_subid;
            }
        }
        released
    }
}

/// Computes `sift_scope_am_stored_share`: covered fraction or 0.0 when unserved.
#[inline]
pub fn stored_share_ratio(ready: bool, covered_raw: u64, base_total_rows: u64) -> f64 {
    if !ready || base_total_rows == 0 {
        return 0.0;
    }
    let covered = covered_raw.min(base_total_rows);
    if base_total_rows - covered > overlay_row_cap(covered) {
        return 0.0;
    }
    (covered as f64) / (base_total_rows as f64)
}

/// Computes superseded COW `(header_blk, part_gen)` blocks in `old_spans` that are valid,
/// not present in `new_blks`, and deduplicated (`sift_scope_am_release_superseded`).
pub fn diff_superseded_cow_spans(
    old_spans: &[(u32, u64)],
    new_blks: &[u32],
    invalid_blk: u32,
) -> Vec<(u32, u64)> {
    let keep: HashSet<u32> = new_blks
        .iter()
        .copied()
        .filter(|&b| b != invalid_blk)
        .collect();
    let mut seen = HashSet::with_capacity(old_spans.len());
    let mut out = Vec::new();
    for &(blk, pgen) in old_spans {
        if blk == invalid_blk || keep.contains(&blk) || !seen.insert(blk) {
            continue;
        }
        out.push((blk, pgen));
    }
    out
}

/// Generic fixed-size ring cache for `ScopeRootCacheEntry` (32 slots) and `btree_memo` (8 slots).
#[derive(Clone, Debug)]
pub struct RingMemo<K, V, const N: usize> {
    slots: Vec<Option<(K, V)>>,
    next_slot: usize,
}

impl<K: Eq, V: Copy, const N: usize> Default for RingMemo<K, V, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq, V: Copy, const N: usize> RingMemo<K, V, N> {
    pub fn new() -> Self {
        Self {
            slots: (0..N).map(|_| None).collect(),
            next_slot: 0,
        }
    }

    pub fn find(&self, pred: impl Fn(&K) -> bool) -> Option<V> {
        for slot in &self.slots {
            if let Some((k, v)) = slot
                && pred(k)
            {
                return Some(*v);
            }
        }
        None
    }

    /// Updates first slot matching `update_pred`, else overwrites ring cursor.
    pub fn upsert(&mut self, key: K, val: V, update_pred: impl Fn(&K) -> bool) {
        for slot in &mut self.slots {
            if let Some((k, _)) = slot
                && update_pred(k)
            {
                *slot = Some((key, val));
                return;
            }
        }
        let idx = self.next_slot % N;
        self.slots[idx] = Some((key, val));
        self.next_slot = (self.next_slot + 1) % N;
    }

    pub fn replace(&mut self, slot: usize, key: K, val: V) {
        self.slots[slot % N] = Some((key, val));
    }

    pub fn invalidate(&mut self, pred: impl Fn(&K, &V) -> bool) {
        for slot in &mut self.slots {
            if let Some((k, v)) = slot
                && pred(k, v)
            {
                *slot = None;
            }
        }
    }
}

/// Candidate btree descriptor for `pair_index` in `col/scope/decl.c`.
#[derive(Copy, Clone, Debug)]
pub struct PairBtreeCand {
    pub oid: u32,
    pub ok: bool,
    pub named: bool,
    pub has_pred: bool,
    pub is_unique: bool,
}

/// Outcome of `select_pair_btree`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PairBtreeChoice {
    Selected(u32),
    NamedNotValid,
    NamedNotFound,
    TwoPartialUnique,
    TwoPartialNonUnique,
    NoneFound,
}

/// Chooses the pair-defining btree per `col/scope/decl.c:pair_index` rules.
pub fn select_pair_btree(cands: &[PairBtreeCand], want_named: bool) -> PairBtreeChoice {
    let mut plain = [0u32; 2];
    let mut partial = [0u32; 2];
    let mut two_partial = [false; 2];

    for c in cands {
        if c.named {
            return if c.ok {
                PairBtreeChoice::Selected(c.oid)
            } else {
                PairBtreeChoice::NamedNotValid
            };
        }
        if !c.ok || want_named {
            continue;
        }
        let m = usize::from(!c.is_unique);
        if !c.has_pred && plain[m] == 0 {
            plain[m] = c.oid;
        } else if c.has_pred && partial[m] != 0 {
            two_partial[m] = true;
        } else if c.has_pred {
            partial[m] = c.oid;
        }
    }
    if want_named {
        return PairBtreeChoice::NamedNotFound;
    }
    for m in 0..2 {
        if two_partial[m] {
            return if m == 0 {
                PairBtreeChoice::TwoPartialUnique
            } else {
                PairBtreeChoice::TwoPartialNonUnique
            };
        }
        if partial[m] != 0 {
            return PairBtreeChoice::Selected(partial[m]);
        }
        if plain[m] != 0 {
            return PairBtreeChoice::Selected(plain[m]);
        }
    }
    PairBtreeChoice::NoneFound
}

/// Checks whether a parked `PairDelta` snapshot matches a live PG snapshot.
#[allow(clippy::too_many_arguments)]
pub fn snapshot_fields_equal(
    a_xmin: u32,
    a_xmax: u32,
    a_curcid: u32,
    a_suboverflowed: bool,
    a_xip: &[u32],
    a_subxip: &[u32],
    b_xmin: u32,
    b_xmax: u32,
    b_curcid: u32,
    b_suboverflowed: bool,
    b_xip: &[u32],
    b_subxip: &[u32],
) -> bool {
    a_xmin == b_xmin
        && a_xmax == b_xmax
        && a_curcid == b_curcid
        && a_suboverflowed == b_suboverflowed
        && a_xip == b_xip
        && a_subxip == b_subxip
}

/// Checks whether a parked journal result (`why`, `nraw`, `parked_cap`) answers a read with `cap`.
#[inline]
pub const fn delta_journal_answers(
    why_ok: bool,
    why_overflow: bool,
    nraw: u32,
    parked_cap: u32,
    cap: u32,
) -> bool {
    if why_ok {
        nraw <= cap
    } else {
        !why_overflow || cap <= parked_cap
    }
}

/// Checks 3-hop `(rel, a, b)` pair uniqueness (`check_hops` in `col/scope/decl.c`).
/// Returns `Some(i)` if hop `i` duplicates an earlier hop `j < i`.
pub fn find_duplicate_hop(hops: [(u32, i16, i16); 3]) -> Option<usize> {
    for i in 0..3 {
        let (rx, xa, xb) = hops[i];
        for &(ry, ya, yb) in &hops[..i] {
            if rx == ry && ((xa == ya && xb == yb) || (xa == yb && xb == ya)) {
                return Some(i);
            }
        }
    }
    None
}
