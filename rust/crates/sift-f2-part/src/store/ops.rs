//! Safe Rust state machines & cost/planning helpers for
//! `src/col/f2/store/{store.c, ops_scope.c, ops_ext.c}`:
//! - Session LRU store cache (`StoreCacheTable`)
//! - Attribute packer classification (`classify_pack_kind`, `classify_cell_kind`)
//! - Planning-scoped scope memoization tables (`ScopePlanMemo`)
//! - Two-hop dirty lookup cost, time-span merging, and preagg coverage/cost math.

use std::collections::HashMap;

use crate::store::state::inval_hits;

/// One session-cached F2 store descriptor (`StoreEntry` in `store.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StoreCacheSlot {
    pub relid: u32,
    pub handle: usize,
    pub ctx: usize,
    pub tick: u64,
    pub relhash: u32,
    pub att_gen: u64,
    pub idx_gen: u64,
    pub att_sig: u64,
    pub idx_sig: u64,
    pub is_index: bool,
}

#[derive(Copy, Clone, Debug)]
struct CacheNode {
    slot: StoreCacheSlot,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Result of probing [`StoreCacheTable`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StoreCacheProbe {
    Miss,
    Hit(usize),
    NeedsVerify {
        need_att: bool,
        need_idx: bool,
        att_sig: u64,
        idx_sig: u64,
    },
}

/// O(1) HashMap + ascending-tick LRU session cache (`store_cache` + `store_lru` in `store.c`).
#[derive(Clone, Debug, Default)]
pub struct StoreCacheTable {
    map: HashMap<u32, usize>,
    nodes: Vec<CacheNode>,
    free: Vec<usize>,
    head: Option<usize>, // oldest tick
    tail: Option<usize>, // newest tick
}

impl StoreCacheTable {
    pub fn new() -> Self {
        Self::default()
    }

    fn unlink(&mut self, idx: usize) {
        let prev = self.nodes[idx].prev.take();
        let next = self.nodes[idx].next.take();
        if let Some(p) = prev {
            self.nodes[p].next = next;
        } else {
            self.head = next;
        }
        if let Some(nx) = next {
            self.nodes[nx].prev = prev;
        } else {
            self.tail = prev;
        }
    }

    fn push_tail(&mut self, idx: usize) {
        let old_tail = self.tail;
        self.nodes[idx].prev = old_tail;
        self.nodes[idx].next = None;
        if let Some(t) = old_tail {
            self.nodes[t].next = Some(idx);
        } else {
            self.head = Some(idx);
        }
        self.tail = Some(idx);
    }

    pub fn cached_handle(&self, relid: u32) -> usize {
        self.map
            .get(&relid)
            .map_or(0, |&idx| self.nodes[idx].slot.handle)
    }

    pub fn probe(&self, relid: u32, att_gen: u64, idx_gen: u64) -> StoreCacheProbe {
        let Some(&idx) = self.map.get(&relid) else {
            return StoreCacheProbe::Miss;
        };
        let s = self.nodes[idx].slot;
        let need_att = s.att_gen != att_gen;
        let need_idx = !s.is_index && s.idx_gen != idx_gen;
        if need_att || need_idx {
            StoreCacheProbe::NeedsVerify {
                need_att,
                need_idx,
                att_sig: s.att_sig,
                idx_sig: s.idx_sig,
            }
        } else {
            StoreCacheProbe::Hit(s.handle)
        }
    }

    pub fn touch(&mut self, relid: u32, tick: u64) -> usize {
        let Some(&idx) = self.map.get(&relid) else {
            return 0;
        };
        self.nodes[idx].slot.tick = tick;
        if self.tail != Some(idx) {
            self.unlink(idx);
            self.push_tail(idx);
        }
        self.nodes[idx].slot.handle
    }

    pub fn update_gens(&mut self, relid: u32, att_gen: u64, idx_gen: u64) -> bool {
        let Some(&idx) = self.map.get(&relid) else {
            return false;
        };
        self.nodes[idx].slot.att_gen = att_gen;
        self.nodes[idx].slot.idx_gen = idx_gen;
        true
    }

    fn alloc_slot(&mut self, node: CacheNode) -> usize {
        if let Some(f) = self.free.pop() {
            self.nodes[f] = node;
            return f;
        }
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    pub fn insert(&mut self, slot: StoreCacheSlot) {
        if let Some(&idx) = self.map.get(&slot.relid) {
            self.nodes[idx].slot = slot;
            if self.tail != Some(idx) {
                self.unlink(idx);
                self.push_tail(idx);
            }
            return;
        }
        let idx = self.alloc_slot(CacheNode {
            slot,
            prev: None,
            next: None,
        });
        self.map.insert(slot.relid, idx);
        self.push_tail(idx);
    }

    pub fn remove(&mut self, relid: u32) -> Option<StoreCacheSlot> {
        let idx = self.map.remove(&relid)?;
        self.unlink(idx);
        let s = self.nodes[idx].slot;
        self.free.push(idx);
        Some(s)
    }

    /// Removes `relid` only if its stored handle matches `expected_handle`.
    pub fn remove_if_handle(
        &mut self,
        relid: u32,
        expected_handle: usize,
    ) -> Option<StoreCacheSlot> {
        let &idx = self.map.get(&relid)?;
        if self.nodes[idx].slot.handle != expected_handle {
            return None;
        }
        self.remove(relid)
    }

    /// Returns the oldest entry's `(relid, ctx, tick)` without removing it.
    pub fn oldest(&self) -> Option<StoreCacheSlot> {
        let idx = self.head?;
        Some(self.nodes[idx].slot)
    }

    /// Removes and returns all entries matching syscache invalidation `hashvalue`.
    pub fn invalidate(&mut self, hashvalue: u32) -> Vec<StoreCacheSlot> {
        let doomed: Vec<u32> = self
            .map
            .iter()
            .filter_map(|(&relid, &idx)| {
                inval_hits(self.nodes[idx].slot.relhash, hashvalue).then_some(relid)
            })
            .collect();
        let mut removed = Vec::with_capacity(doomed.len());
        for relid in doomed {
            if let Some(s) = self.remove(relid) {
                removed.push(s);
            }
        }
        removed
    }
}

/// Packer kind enum matching `PackKind` in `store.c`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum StorePackKind {
    Num64 = 0,
    BareName = 1,
    BareVarlena = 2,
    Float4 = 3,
    Float8 = 4,
    Int64 = 5,
    Int32 = 6,
    Int16 = 7,
    Int8 = 8,
    Fixed = 9,
    CString = 10,
    Varlena = 11,
}

use sift_abi::pg::{FLOAT4OID, FLOAT8OID, NAMEOID};

pub fn classify_pack_kind(
    is_num64: bool,
    headerless: bool,
    is_bare_bytes: bool,
    atttypid: u32,
    attbyval: bool,
    attlen: i16,
) -> StorePackKind {
    if is_num64 {
        return StorePackKind::Num64;
    }
    if headerless && is_bare_bytes {
        return if atttypid == NAMEOID {
            StorePackKind::BareName
        } else {
            StorePackKind::BareVarlena
        };
    }
    if attbyval {
        return match (atttypid, attlen) {
            (FLOAT4OID, _) => StorePackKind::Float4,
            (FLOAT8OID, _) => StorePackKind::Float8,
            (_, 8) => StorePackKind::Int64,
            (_, 4) => StorePackKind::Int32,
            (_, 2) => StorePackKind::Int16,
            _ => StorePackKind::Int8,
        };
    }
    if attlen > 0 {
        StorePackKind::Fixed
    } else if attlen == -2 {
        StorePackKind::CString
    } else {
        StorePackKind::Varlena
    }
}

// ---------------------------------------------------------------------------
// Planning-scoped scope memoization (`src/col/f2/store/ops_scope.c`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ScopeMemoKey {
    pub base_oid: u32,
    pub summary_oid: u32,
    pub ord: i32,
    pub keys: Vec<i64>,
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ScopeKeyRowsVal {
    pub inval: u64,
    pub cid: u32,
    pub ok: bool,
    pub rows: u64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeKeyStateVal {
    pub inval: u64,
    pub cid: u32,
    pub ok: bool,
    pub published: bool,
    pub dirty_members: i32,
    pub dirty_lookup_pages: f64,
}

/// Epoch-resetting planner memoization cache for `scope_key_rows` and `scope_key_summary_state`.
#[derive(Clone, Debug, Default)]
pub struct ScopePlanMemo {
    rows_epoch: u64,
    rows_map: HashMap<ScopeMemoKey, ScopeKeyRowsVal>,
    state_epoch: u64,
    state_map: HashMap<ScopeMemoKey, ScopeKeyStateVal>,
}

#[derive(Debug)]
pub struct StoreStateArgs {
    pub epoch: u64,
    pub key: ScopeMemoKey,
    pub inval: u64,
    pub cid: u32,
    pub ok: bool,
    pub published: bool,
    pub dirty_members: i32,
    pub dirty_lookup_pages: f64,
}
impl ScopePlanMemo {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup_rows(
        &mut self,
        epoch: u64,
        key: &ScopeMemoKey,
        inval: u64,
        cid: u32,
    ) -> Option<(bool, u64)> {
        if self.rows_epoch != epoch {
            self.rows_map.clear();
            self.rows_epoch = epoch;
            return None;
        }
        let v = self.rows_map.get(key)?;
        (v.inval == inval && v.cid == cid).then_some((v.ok, v.rows))
    }

    pub fn store_rows(
        &mut self,
        epoch: u64,
        key: ScopeMemoKey,
        inval: u64,
        cid: u32,
        ok: bool,
        rows: u64,
    ) {
        if self.rows_epoch != epoch {
            self.rows_map.clear();
            self.rows_epoch = epoch;
        }
        self.rows_map.insert(
            key,
            ScopeKeyRowsVal {
                inval,
                cid,
                ok,
                rows,
            },
        );
    }

    pub fn lookup_state(
        &mut self,
        epoch: u64,
        key: &ScopeMemoKey,
        inval: u64,
        cid: u32,
    ) -> Option<ScopeKeyStateVal> {
        if self.state_epoch != epoch {
            self.state_map.clear();
            self.state_epoch = epoch;
            return None;
        }
        let v = self.state_map.get(key)?;
        (v.inval == inval && v.cid == cid).then_some(*v)
    }

    pub fn store_state(
        &mut self,
        StoreStateArgs {
            epoch,
            key,
            inval,
            cid,
            ok,
            published,
            dirty_members,
            dirty_lookup_pages,
        }: StoreStateArgs,
    ) {
        if self.state_epoch != epoch {
            self.state_map.clear();
            self.state_epoch = epoch;
        }
        self.state_map.insert(
            key,
            ScopeKeyStateVal {
                inval,
                cid,
                ok,
                published,
                dirty_members,
                dirty_lookup_pages,
            },
        );
    }
}

/// Estimates dirty two-hop lookup pages (`twohop_dirty_lookup_pages` in `ops_scope.c`).
pub fn twohop_dirty_lookup_pages_cost(
    sum_pages: f64,
    pair_pages: f64,
    joined_tuples: f64,
    via_tuples: f64,
    dirty_members: i32,
) -> f64 {
    let journal_and_ckpt = sum_pages.max(1.0) + 16.0;
    let fanout = if via_tuples > 0.0 {
        (joined_tuples / (via_tuples / 32.0).max(1.0)).max(1.0)
    } else {
        1.0
    };
    let reverse_probes = f64::from(dirty_members) * (6.0 + (fanout * 0.25).min(32.0));
    journal_and_ckpt + pair_pages + reverse_probes.min(pair_pages * 2.0)
}

/// Merges per-qual `(lo, hi)` windows multiplied by `unit` into a `SiftScopeSpan`
/// (`scope_time_span` in `ops_scope.c`). Returns `(lo, hi, hi_open, all)`.
pub fn merge_scope_time_windows(windows: &[(i64, i64)], unit: i64) -> (i64, i64, bool, bool) {
    let mut span_lo = i64::MIN;
    let mut span_hi = i64::MAX;
    for &(lo_in, hi_in) in windows {
        if lo_in == i64::MAX {
            return (i64::MIN, i64::MAX, true, true);
        }
        let lo = if lo_in == i64::MIN {
            i64::MIN
        } else {
            let Some(m) = lo_in.checked_mul(unit) else {
                return (i64::MIN, i64::MAX, true, true);
            };
            m
        };
        let hi = if hi_in == i64::MAX {
            i64::MAX
        } else {
            let Some(h1) = hi_in.checked_add(1).and_then(|v| v.checked_mul(unit)) else {
                return (i64::MIN, i64::MAX, true, true);
            };
            h1
        };
        span_lo = span_lo.max(lo);
        span_hi = span_hi.min(hi);
    }
    let hi_open = span_hi == i64::MAX;
    let all = span_lo == i64::MIN && hi_open;
    (span_lo, span_hi, hi_open, all)
}

/// Computes preagg stored read pages & decode work scaling (`f2_preagg_stored_read_cost` in `ops_ext.c`).
pub fn scale_preagg_stored_read_pages(
    rel_pages: f64,
    rows: f64,
    stored: f64,
    route_share: Option<f64>,
    prune_share_ppm: i32,
    range_prune: Option<f64>,
    key_share: Option<f64>,
) -> (f64, f64) {
    let mut pages = rel_pages * stored;
    if pages <= 0.0 {
        return (0.0, 0.0);
    }
    let mut scale = 1.0;
    if let Some(rs) = route_share
        && (0.0..1.0).contains(&rs)
    {
        scale *= rs;
    }
    if prune_share_ppm > 0 && prune_share_ppm < 1_000_000 {
        scale *= f64::from(prune_share_ppm) / 1_000_000.0;
    } else if let Some(rp) = range_prune {
        scale *= rp;
    }
    if let Some(ks) = key_share
        && (0.0..1.0).contains(&ks)
    {
        scale = scale.min(ks);
    }
    if scale < 1.0 {
        pages = (pages * scale).max(1.0);
    }
    (pages, (rows * stored).max(0.0))
}

/// Computes clean-row fraction for one part in `f2_preagg_answered` (`ops_ext.c`).
pub fn preagg_part_clean_fraction(nrows: u64, ndead: u64, is_unnest: bool, gran_rows: u64) -> f64 {
    if nrows == 0 {
        return 0.0;
    }
    if is_unnest {
        if ndead == 0 {
            1.0
        } else {
            (1.0 - (ndead as f64) * (gran_rows as f64) / (nrows as f64).max(1.0)).max(0.0)
        }
    } else if ndead.saturating_mul(20) <= nrows {
        1.0
    } else {
        0.0
    }
}

/// Computes covered granule ratio from `gran_dir[0..=ng]` (`cube_granule_coverage` in `ops_ext.c`).
pub fn cube_granule_coverage_ratio(dir: &[u32], ng: u32) -> f64 {
    if ng == 0 || dir.len() <= ng as usize {
        return 0.0;
    }
    let mut covered = 0u32;
    for g in 0..(ng as usize) {
        if dir[g + 1] > dir[g] {
            covered += 1;
        }
    }
    f64::from(covered) / f64::from(ng)
}

/// Pure-Rust descriptor check matching `cube_matches_row` (`ops_ext.c`, before `quals_match_cube`).
#[derive(Copy, Clone, Debug)]
pub struct RowAggCheckItem {
    pub kind: u8,
    pub phys_leaf: i32,
    pub is_text: bool,
    pub is_f64: bool,
    pub is_numeric_non_jleaf: bool,
}

pub const SAGG_KIND_COUNT_STAR: u8 = 0;
pub(crate) const SAGG_KIND_GROUPING: u8 = 1;
pub const SAGG_KIND_COUNT: u8 = 2;
pub(crate) const SAGG_KIND_COUNT_DISTINCT: u8 = 3;
pub const SAGG_KIND_SUM_OR_AVG: u8 = 4;
pub(crate) const SAGG_KIND_BOOL_AGG: u8 = 5;

use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
const SIFT_PMEAS_NUM64: u8 = 2;
const SIFT_PMEAS_F4: u8 = 3;

#[derive(Debug)]
pub struct CubeMatchesRowSpecArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub cube_flags: u8,
    pub dim_leaves: &'a0 [u16],
    pub dim_kinds: &'a1 [u8],
    pub meas_leaves: &'a2 [u16],
    pub meas_kinds: &'a3 [u8],
    pub dist_leaves: &'a4 [u16],
    pub key_leaves: &'a5 [(i32, bool)],
    pub fcol_leaves: &'a6 [(i32, bool)],
    pub aggs: &'a7 [RowAggCheckItem],
    pub exact_float: bool,
}
pub fn cube_matches_row_spec(
    CubeMatchesRowSpecArgs {
        cube_flags,
        dim_leaves,
        dim_kinds,
        meas_leaves,
        meas_kinds,
        dist_leaves,
        key_leaves,
        fcol_leaves,
        aggs,
        exact_float,
    }: CubeMatchesRowSpecArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    if (cube_flags & SIFT_PCUBE_ELEMENTS) != 0 {
        return false;
    }
    let find_in = |sl: &[u16], leaf: i32| -> Option<usize> {
        (leaf >= 0)
            .then(|| sl.iter().position(|&l| i32::from(l) == leaf))
            .flatten()
    };

    for &(leaf, is_text) in key_leaves.iter().chain(fcol_leaves.iter()) {
        let want = if is_text {
            SIFT_PDIM_DICT32
        } else {
            SIFT_PDIM_INT64
        };
        let Some(d) = find_in(dim_leaves, leaf) else {
            return false;
        };
        if dim_kinds[d] != want {
            return false;
        }
    }

    for a in aggs {
        if a.kind == SAGG_KIND_COUNT_STAR || a.kind == SAGG_KIND_GROUPING {
            continue;
        }
        if a.phys_leaf < 0 {
            return false;
        }
        if a.kind == SAGG_KIND_COUNT_DISTINCT {
            let want = if a.is_text {
                SIFT_PDIM_DICT32
            } else {
                SIFT_PDIM_INT64
            };
            if find_in(dist_leaves, a.phys_leaf).is_none()
                && find_in(dim_leaves, a.phys_leaf).is_none_or(|d| dim_kinds[d] != want)
            {
                return false;
            }
            continue;
        }
        if exact_float && a.is_f64 && a.kind == SAGG_KIND_SUM_OR_AVG {
            return false;
        }
        let m = find_in(meas_leaves, a.phys_leaf);
        let d = find_in(dim_leaves, a.phys_leaf);
        if a.kind == SAGG_KIND_BOOL_AGG {
            let meas_ok = m.is_some_and(|mi| meas_kinds[mi] < SIFT_PMEAS_F4);
            let dim_ok = d.is_some_and(|di| dim_kinds[di] == SIFT_PDIM_INT64);
            if !meas_ok && !dim_ok {
                return false;
            }
        } else if let Some(mi) = m {
            if (meas_kinds[mi] >= SIFT_PMEAS_F4) != a.is_f64 {
                return false;
            }
            if a.is_numeric_non_jleaf && meas_kinds[mi] != SIFT_PMEAS_NUM64 {
                return false;
            }
        } else if !(a.kind == SAGG_KIND_COUNT && d.is_some()) {
            return false;
        }
    }
    true
}
