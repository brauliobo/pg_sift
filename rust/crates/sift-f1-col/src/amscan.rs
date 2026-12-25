#![forbid(unsafe_code)]

//! Format 1 Access Method Scan (`ambeginscan`/`amrescan`/`amgetbitmap`/`amgettuple`),
//! k-way `OrdMerge` over `COGD` global-order blocks + write buffers, and
//! `amcostestimate` (`src/col/f1/amscan/*`).

use core::cmp::Ordering;
use std::collections::BinaryHeap;

use sift_col_api::{ColIndexStats, ColPred, ColSource, ColVisibility};
use sift_f1_store::gorder::CogdBlock;
use sift_f1_store::wire::SiftKey;
use sift_host::{Host, SiftError};

/// Per-entry liveness/visibility state (`SIFT_GORD_*` in `col/f1/amscan/ord_merge.h`).
#[repr(i8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OrdState {
    Exact = 1,
    Check = 0,
    Dead = -1,
    Unknown = -2,
}

/// Bound & pin conditions for an ordered scan (`SiftOrdBound`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OrdBound {
    pub lo: Option<i64>,
    pub hi: Option<i64>,
    pub in_list: Vec<i64>,
    pub pin_leaf: Vec<usize>,
    pub pin_val: Vec<i64>,
}

impl OrdBound {
    #[inline]
    pub fn admits(&self, key: i64) -> bool {
        if let Some(lo) = self.lo
            && key < lo
        {
            return false;
        }
        if let Some(hi) = self.hi
            && key > hi
        {
            return false;
        }
        if !self.in_list.is_empty() && self.in_list.binary_search(&key).is_err() {
            return false;
        }
        true
    }
}

/// One ordered entry yielded by [`OrdMerge`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OrdEntry {
    pub key: i64,
    pub is_null: bool,
    pub tid: SiftKey,
    pub src_idx: usize,
    pub state: OrdState,
}

/// One sorted stream feeding [`OrdMerge`] (either a decoded `COGD` block or sorted wbuf entries).
#[derive(Clone, Debug)]
pub struct OrdStream {
    pub seg_gen: u64,
    pub entries: Vec<(i64, bool, SiftKey, OrdState)>,
    pub is_ends_only: bool,
    pub is_compact: bool,
}

impl OrdStream {
    /// Materializes a [`CogdBlock`] into an [`OrdStream`] ready for k-way merge.
    pub fn from_cogd<H: Host>(
        host: &H,
        seg_gen: u64,
        block: &CogdBlock,
        exact_all: bool,
        dead_tids: &std::collections::HashSet<SiftKey>,
    ) -> Result<Self, SiftError> {
        let mut entries = Vec::with_capacity(block.header.entries as usize);
        let nvals = block.header.values as usize;
        let mut global_idx = 0usize;
        for c in 0..block.header.chunks {
            let (keys, addrs) = block.decode_chunk(host, c)?;
            for (k, addr) in keys.into_iter().zip(addrs) {
                let is_null = global_idx >= nvals;
                let state = if dead_tids.contains(&addr) {
                    OrdState::Dead
                } else if exact_all {
                    OrdState::Exact
                } else {
                    OrdState::Check
                };
                entries.push((k, is_null, addr, state));
                global_idx += 1;
            }
        }
        Ok(Self {
            seg_gen,
            entries,
            is_ends_only: block.header.is_ends_only(),
            is_compact: block.header.version == sift_f1_store::gorder::SIFT_CGORD_VERSION_COMPACT
                || block.header.version == sift_f1_store::gorder::SIFT_CGORD_VERSION_GROUPQ,
        })
    }

    /// Builds an [`OrdStream`] from in-memory `(Option<key>, tid)` entries (e.g. a write buffer).
    pub fn from_wbuf_pairs(seg_gen: u64, mut pairs: Vec<(Option<i64>, SiftKey)>) -> Self {
        pairs.sort_by(|a, b| match (a.0, b.0) {
            (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.1.cmp(&b.1)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.1.cmp(&b.1),
        });
        let entries = pairs
            .into_iter()
            .map(|(k, tid)| (k.unwrap_or(0), k.is_none(), tid, OrdState::Check))
            .collect();
        Self {
            seg_gen,
            entries,
            is_ends_only: false,
            is_compact: false,
        }
    }
}

/// K-way ordered merge over multiple [`OrdStream`]s (`SiftOrdMerge` in `ord_merge.c`).
#[derive(Debug)]
pub struct OrdMerge {
    desc: bool,
    nulls_first: bool,
    bound: OrdBound,
    streams: Vec<Vec<(i64, bool, SiftKey, OrdState)>>,
    cursors: Vec<usize>,
    heap: BinaryHeap<MergeNode>,
    last_tid: Option<SiftKey>,
    last_repeated: bool,
    has_ends: bool,
    short: bool,
    has_compact: bool,
}

#[derive(Copy, Clone, Debug)]
struct MergeNode {
    key: i64,
    is_null: bool,
    tid: SiftKey,
    src_idx: usize,
    state: OrdState,
    desc: bool,
    nulls_first: bool,
}

impl MergeNode {
    fn cmp_asc_order(&self, other: &Self) -> Ordering {
        match (self.is_null, other.is_null) {
            (true, true) => return self.tid.cmp(&other.tid),
            (true, false) => {
                return if self.nulls_first {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            (false, true) => {
                return if self.nulls_first {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (false, false) => {}
        }
        let kord = self.key.cmp(&other.key);
        let directed = if self.desc { kord.reverse() } else { kord };
        directed.then_with(|| self.tid.cmp(&other.tid))
    }
}

impl PartialEq for MergeNode {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_asc_order(other) == Ordering::Equal
    }
}
impl Eq for MergeNode {}
impl PartialOrd for MergeNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for MergeNode {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap is max-heap -> reverse for min-heap in desired scan direction.
        other.cmp_asc_order(self)
    }
}

impl OrdMerge {
    pub fn open(sources: Vec<OrdStream>, desc: bool, nulls_first: bool, bound: OrdBound) -> Self {
        let has_ends = sources.iter().any(|s| s.is_ends_only);
        let has_compact = sources.iter().any(|s| s.is_compact);
        let mut streams = Vec::with_capacity(sources.len());
        let mut cursors = Vec::with_capacity(sources.len());
        let mut heap = BinaryHeap::with_capacity(sources.len());

        for (src_idx, s) in sources.into_iter().enumerate() {
            let mut filtered: Vec<(i64, bool, SiftKey, OrdState)> = s
                .entries
                .into_iter()
                .filter(|&(k, is_null, _, _)| {
                    if is_null {
                        bound.lo.is_none() && bound.hi.is_none() && bound.in_list.is_empty()
                    } else {
                        bound.admits(k)
                    }
                })
                .collect();
            // Arrange stream entries in scan direction so cursor walks forward.
            filtered.sort_by(|a, b| {
                let na = MergeNode {
                    key: a.0,
                    is_null: a.1,
                    tid: a.2,
                    src_idx,
                    state: a.3,
                    desc,
                    nulls_first,
                };
                let nb = MergeNode {
                    key: b.0,
                    is_null: b.1,
                    tid: b.2,
                    src_idx,
                    state: b.3,
                    desc,
                    nulls_first,
                };
                na.cmp_asc_order(&nb)
            });
            if let Some(&(key, is_null, tid, state)) = filtered.first() {
                heap.push(MergeNode {
                    key,
                    is_null,
                    tid,
                    src_idx,
                    state,
                    desc,
                    nulls_first,
                });
                cursors.push(1);
            } else {
                cursors.push(0);
            }
            streams.push(filtered);
        }

        Self {
            desc,
            nulls_first,
            bound,
            streams,
            cursors,
            heap,
            last_tid: None,
            last_repeated: false,
            has_ends,
            short: false,
            has_compact,
        }
    }

    /// Pops the next merged entry in scan order, skipping dead entries and repeated TIDs.
    pub fn next_entry(&mut self) -> Option<OrdEntry> {
        self.last_repeated = false;
        while let Some(node) = self.heap.pop() {
            let idx = node.src_idx;
            if let Some(&(key, is_null, tid, state)) = self.streams[idx].get(self.cursors[idx]) {
                self.cursors[idx] += 1;
                self.heap.push(MergeNode {
                    key,
                    is_null,
                    tid,
                    src_idx: idx,
                    state,
                    desc: self.desc,
                    nulls_first: self.nulls_first,
                });
            } else if self.has_ends {
                self.short = true;
            }
            if node.state == OrdState::Dead {
                continue;
            }
            if self.last_tid == Some(node.tid) {
                self.last_repeated = true;
                continue;
            }
            self.last_tid = Some(node.tid);
            return Some(OrdEntry {
                key: node.key,
                is_null: node.is_null,
                tid: node.tid,
                src_idx: node.src_idx,
                state: node.state,
            });
        }
        None
    }

    /// Fast-cuts up to `k` leading `Exact` entries (`sift_ordm_skip`), returning `(skipped_exact, pending_to_check)`.
    pub fn skip(&mut self, k: usize) -> (usize, Vec<OrdEntry>) {
        if self.has_ends || self.nulls_first || k == 0 {
            return (0, Vec::new());
        }
        let mut skipped = 0usize;
        let mut pending = Vec::new();
        while skipped + pending.len() < k {
            let Some(ent) = self.next_entry() else {
                break;
            };
            if ent.state == OrdState::Exact {
                skipped += 1;
            } else {
                pending.push(ent);
            }
        }
        (skipped, pending)
    }

    #[inline]
    pub const fn last_repeated(&self) -> bool {
        self.last_repeated
    }

    #[inline]
    pub const fn has_ends(&self) -> bool {
        self.has_ends
    }

    #[inline]
    pub const fn is_short(&self) -> bool {
        self.short
    }

    #[inline]
    pub const fn is_compact(&self) -> bool {
        self.has_compact
    }

    #[inline]
    pub fn bound(&self) -> &OrdBound {
        &self.bound
    }
}

/// Access-method scan descriptor (`ambeginscan` / `amrescan` / `amgetbitmap` / `amgettuple`).
#[derive(Debug)]
pub struct AmScanDesc {
    preds: Vec<ColPred>,
    tids: Vec<SiftKey>,
    cursor: usize,
    active: bool,
}

impl Default for AmScanDesc {
    fn default() -> Self {
        Self::beginscan()
    }
}

impl AmScanDesc {
    pub fn beginscan() -> Self {
        Self {
            preds: Vec::new(),
            tids: Vec::new(),
            cursor: 0,
            active: false,
        }
    }

    pub fn rescan(&mut self, preds: Vec<ColPred>) {
        self.preds = preds;
        self.tids.clear();
        self.cursor = 0;
        self.active = false;
    }

    /// Collects all matching visible TIDs (`amgetbitmap`).
    pub fn getbitmap<S: ColSource>(
        &mut self,
        src: &mut S,
        vis: &mut dyn ColVisibility,
    ) -> Result<Vec<SiftKey>, SiftError> {
        src.begin(&self.preds, 0, u32::MAX)?;
        let mut out = Vec::new();
        while let Some(unit) = src.next_unit()? {
            let mut sel = src.sel_all(&unit)?;
            if !src.filter(&unit, &self.preds, &mut sel)? {
                continue;
            }
            if !src.vet(&unit, vis, &mut sel)? {
                continue;
            }
            out.extend(src.tids(&unit, &sel)?);
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Returns the next matching visible TID (`amgettuple`).
    pub fn gettuple<S: ColSource>(
        &mut self,
        src: &mut S,
        vis: &mut dyn ColVisibility,
    ) -> Result<Option<SiftKey>, SiftError> {
        if !self.active {
            self.tids = self.getbitmap(src, vis)?;
            self.cursor = 0;
            self.active = true;
        }
        let item = self.tids.get(self.cursor).copied();
        if item.is_some() {
            self.cursor += 1;
        }
        Ok(item)
    }

    pub fn endscan(&mut self) {
        self.tids.clear();
        self.cursor = 0;
        self.active = false;
    }
}

/// Planner cost estimation output (`amcostestimate` in `col/f1/amscan/cost.c`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct AmCostEstimate {
    pub startup_cost: f64,
    pub total_cost: f64,
    pub selectivity: f64,
    pub correlation: f64,
    pub index_pages: f64,
}

/// Estimates startup/total scan cost and selectivity for an F1 `sift_col` index (`amcostestimate`).
pub fn amcostestimate(
    stats: &ColIndexStats,
    npreds: usize,
    ordered_limit: Option<u64>,
    point_lookup: bool,
) -> AmCostEstimate {
    let pages = (stats.bytes as f64 / 8192.0).max(1.0);
    let nrows = (stats.nrows as f64).max(1.0);
    let selectivity = if point_lookup {
        (1.0 / nrows).clamp(1e-6, 0.01)
    } else if npreds == 0 {
        1.0
    } else {
        (0.25_f64.powi(npreds as i32)).clamp(1e-5, 1.0)
    };
    let startup_cost = 0.05 * (stats.nsegments.max(1) as f64) + 0.01 * (stats.nwbuf as f64);
    let scan_pages = if let Some(limit) = ordered_limit {
        ((limit as f64 / nrows) * pages).clamp(1.0, pages)
    } else if point_lookup {
        (stats.nsegments.max(1) as f64) * 2.0
    } else {
        pages * selectivity.sqrt()
    };
    let cpu_cost = nrows * selectivity * 0.0025;
    let total_cost = startup_cost + scan_pages + cpu_cost;
    let correlation = if stats.keyed_frac > 0.5 { 0.9 } else { 0.25 };
    AmCostEstimate {
        startup_cost,
        total_cost,
        selectivity,
        correlation,
        index_pages: pages,
    }
}
