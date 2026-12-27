//! Safe Rust transaction-local maintenance request queue, vacuum part sealing,
//! and vacuum compaction-group planning (`src/col/f2/vacuum/{request,seal,plan}.c`).

use std::collections::{HashMap, HashSet};

use sift_host::SiftError;

use crate::vacuum::{SIFT_COMPACT_REWRITE_DEAD, vac_noted_sealable, vac_select_settled_l0_mask};

pub const SIFT_MK_SCOPE_REFRESH: i32 = 4;
pub const SIFT_MK_TAIL_SHRINK: i32 = 8;
pub(crate) const SIFT_COMPACT_LIGHT: i32 = 2;
pub use sift_abi::format::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};
pub const INVALID_BLK: u32 = u32::MAX;

/// Coalescing key for pending transaction-local maintenance requests (`AskedKey`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct AskedKey {
    pub rel: u32,
    pub kind: i32,
    pub part_id: u64,
}

/// One queued maintenance request storing its opaque C `SiftMaintReq` bytes.
#[derive(Clone, Debug)]
pub struct QueuedReq {
    pub key: AskedKey,
    pub db: u32,
    pub raw: Vec<u8>,
}

/// Per-backend transaction-local coalescing queue (`request.c`).
#[derive(Debug, Default)]
pub struct MaintReqQueue {
    items: Vec<Option<QueuedReq>>,
    index: HashMap<AskedKey, usize>,
}

impl MaintReqQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Inserts `req` or merges it into the existing entry with the same `(rel, kind, part_id)`.
    /// Returns `true` when a new entry was inserted, `false` when merged into an existing one.
    pub fn insert_or_merge<F>(&mut self, key: AskedKey, db: u32, raw: Vec<u8>, merge: F) -> bool
    where
        F: FnOnce(&mut [u8], &[u8]),
    {
        if let Some(&slot) = self.index.get(&key)
            && let Some(existing) = self.items.get_mut(slot).and_then(Option::as_mut)
        {
            merge(&mut existing.raw, &raw);
            return false;
        }
        let slot = self.items.len();
        self.items.push(Some(QueuedReq { key, db, raw }));
        self.index.insert(key, slot);
        true
    }

    /// Removes all queued requests for `relid` except `SIFT_MK_SCOPE_REFRESH`.
    pub fn clear_rel(&mut self, relid: u32) {
        self.index.retain(|k, &mut slot| {
            if k.rel == relid && k.kind != SIFT_MK_SCOPE_REFRESH {
                if let Some(cell) = self.items.get_mut(slot) {
                    *cell = None;
                }
                false
            } else {
                true
            }
        });
    }

    /// Drains all queued requests in first-ask order and clears the queue.
    pub fn drain_all(&mut self) -> Vec<QueuedReq> {
        self.index.clear();
        self.items.drain(..).flatten().collect()
    }

    /// Clears all queued requests without returning them (on xact abort).
    pub fn clear_all(&mut self) {
        self.index.clear();
        self.items.clear();
    }

    /// Counts queued asks matching `(relid, kind)` (`+1` for partition-scoped, `-1` for whole-rel).
    pub fn count_asked(&self, relid: u32, kind: i32) -> i32 {
        let mut n = 0i32;
        for item in self.items.iter().flatten() {
            if item.key.rel == relid && item.key.kind == kind {
                n += if item.key.part_id != 0 { 1 } else { -1 };
            }
        }
        n
    }
}

/// Summary of one part descriptor for vacuum sealing (`seal.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct SealPartSummary {
    pub part_gen: u64,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub flags: u16,
}

/// Host abstraction for `seal.c` part sealing and DV settling.
pub trait VacSealHost {
    fn try_seal_part(&mut self, part_idx: usize) -> Result<bool, SiftError>;
    fn dv_refresh_and_settle_due(&mut self, part_idx: usize) -> Result<bool, SiftError>;
    fn dv_settle_part(&mut self, part_idx: usize) -> Result<(), SiftError>;
    fn seal_due(&mut self, part_idx: usize) -> Result<bool, SiftError>;
    fn mark_all_visible(&mut self, part_idx: usize);
    fn record_update(&mut self, part_idx: usize);
}

/// Outcome of [`scan_unsealed_parts`].
#[derive(Clone, Debug, Default)]
pub struct UnsealedScanOut {
    pub needs_commit: bool,
    pub all_settled: bool,
    pub sealable: Vec<(u64, u32)>,
}

/// Scans parts without partition lock (`has_unsealed` in `seal.c`).
pub fn scan_unsealed_parts<H: VacSealHost>(
    host: &mut H,
    parts: &[SealPartSummary],
) -> Result<UnsealedScanOut, SiftError> {
    let mut sealable = Vec::new();
    let mut dv_due = false;
    let mut all_settled = true;

    for (idx, p) in parts.iter().enumerate() {
        if p.dv_blk != INVALID_BLK {
            all_settled = false;
        }
        if host.try_seal_part(idx)? {
            all_settled = false;
            sealable.push((p.part_gen, p.header_blk));
        } else {
            if (u32::from(p.flags) & SIFT_PART_FLAG_ALL_VISIBLE) == 0 {
                all_settled = false;
            }
            if !dv_due
                && p.dv_blk != INVALID_BLK
                && (u32::from(p.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
                && host.dv_refresh_and_settle_due(idx)?
            {
                dv_due = true;
            }
        }
    }
    Ok(UnsealedScanOut {
        needs_commit: dv_due || !sealable.is_empty(),
        all_settled,
        sealable,
    })
}

/// Applies DV settling and sealing under the partition lock (`sift_f2_vac_settle_or_seal_parts`).
/// Returns number of updated parts recorded via `host.record_update`.
#[allow(clippy::too_many_arguments)]
pub fn apply_settle_or_seal_parts<H: VacSealHost>(
    host: &mut H,
    parts: &[SealPartSummary],
    all: bool,
    gens: &[u64],
    settle_dv: bool,
    has_seal_hc: bool,
    prechecked: &[(u64, u32)],
) -> Result<usize, SiftError> {
    let want: HashSet<u64> = if all {
        HashSet::new()
    } else {
        gens.iter().copied().collect()
    };
    let mut nupdate = 0usize;
    for (idx, p) in parts.iter().enumerate() {
        if !all && !want.contains(&p.part_gen) {
            continue;
        }
        let mut changed = false;
        if settle_dv && p.dv_blk != INVALID_BLK && host.dv_refresh_and_settle_due(idx)? {
            host.dv_settle_part(idx)?;
            changed = true;
        }
        if has_seal_hc {
            if host.try_seal_part(idx)? {
                changed = true;
            }
        } else if !prechecked.is_empty()
            && host.seal_due(idx)?
            && vac_noted_sealable(prechecked, p.part_gen, p.header_blk)
        {
            host.mark_all_visible(idx);
            changed = true;
        }
        if changed {
            host.record_update(idx);
            nupdate += 1;
        }
    }
    Ok(nupdate)
}

/// Computes the settled-L0 keep mask and crowded flag (`select_settled_l0` in `plan.c`).
pub fn select_settled_l0_indices(
    levels: &[u8],
    settled: &[bool],
    l0_max: u32,
) -> Option<(Vec<usize>, bool)> {
    let (mask, crowded) = vac_select_settled_l0_mask(levels, settled, l0_max)?;
    let indices: Vec<usize> = mask
        .iter()
        .enumerate()
        .filter_map(|(i, &k)| k.then_some(i))
        .collect();
    Some((indices, crowded))
}

/// Filters hopeless single-part unsettled groups in `SIFT_COMPACT_LIGHT` mode (`plan.c`).
/// Returns indices of groups to drop.
pub fn find_hopeless_light_groups(
    mode: i32,
    compact_flags: u8,
    groups: &[(bool, usize, u64)],
    part_settled: &[(u64, bool)],
) -> Vec<bool> {
    let mut keep = vec![true; groups.len()];
    if mode != SIFT_COMPACT_LIGHT || (compact_flags & SIFT_COMPACT_REWRITE_DEAD) != 0 {
        return keep;
    }
    for (k, &(is_join, n, gen0)) in groups.iter().enumerate() {
        if !is_join
            && n == 1
            && let Some(&(_, settled)) = part_settled.iter().find(|&&(g, _)| g == gen0)
            && !settled
        {
            keep[k] = false;
        }
    }
    keep
}
