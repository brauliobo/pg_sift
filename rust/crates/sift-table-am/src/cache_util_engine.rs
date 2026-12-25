#![forbid(unsafe_code)]

//! Safe Rust engines for:
//! - Format 2 `RowIndex` hash index (`src/table/f2/cache_pg.c`),
//! - Format 2 granule TID-coverage & failed-insert counting (`cache_pg.c`),
//! - Format 2 orphan-batch admitted TID set & VM clear-range batching (`vm/pg_bridge.c`),
//! - Table utility option & statement classification (`src/table/pg_ext.c`).

use std::collections::{HashMap, HashSet};

use crate::vm_plan::{
    SIFT_TBL_OFFMASK_WORDS, SIFT_TBL_ROWS_PER_VBLOCK, SIFT_VM_BLOCKS_PER_PAGE,
    SIFT_VM_BLOCKS_PER_WORD, SIFT_VM_WORDS_PER_PAGE, vm_words_mark,
};
use crate::vm_sweep::SIFT_VM_LOCK_SLOTS;

// ============================================================================
// 1. Format 2 Chain-Cache RowIndex (`cache_pg.c`)
// ============================================================================

/// Safe Rust hash index mapping 48-bit TID key -> chain of record indices (newest first).
#[derive(Clone, Debug, Default)]
pub struct F2RowIndex {
    newest: HashMap<u64, i32>,
    prev: Vec<i32>,
    keys: Vec<u64>,
}

impl F2RowIndex {
    pub fn push(&mut self, key: u64, idx: i32) {
        let pos = idx.max(0) as usize;
        if pos >= self.prev.len() {
            self.prev.resize(pos + 1, -1);
            self.keys.resize(pos + 1, 0);
        }
        let old = self.newest.insert(key, idx).unwrap_or(-1);
        self.prev[pos] = old;
        self.keys[pos] = key;
    }

    pub fn push_skipped(&mut self, idx: i32) {
        let pos = idx.max(0) as usize;
        if pos >= self.prev.len() {
            self.prev.resize(pos + 1, -1);
            self.keys.resize(pos + 1, 0);
        }
        self.prev[pos] = -1;
    }

    #[must_use]
    pub fn newest(&self, key: u64) -> i32 {
        self.newest.get(&key).copied().unwrap_or(-1)
    }

    #[must_use]
    pub fn prev(&self, idx: i32) -> i32 {
        if idx < 0 {
            return -1;
        }
        self.prev.get(idx as usize).copied().unwrap_or(-1)
    }
}

/// Tests whether `[tid_min, tid_max]` spans exactly `nrows` consecutive TIDs
/// (`r3_holds_all_tids` in `cache_pg.c`).
#[must_use]
pub const fn granule_holds_all_tids(tid_min: u64, tid_max: u64, nrows: u16) -> bool {
    let vn = tid_min >> 16;
    let vx = tid_max >> 16;
    let on = (tid_min & 0xFFFF) as u32;
    let ox = (tid_max & 0xFFFF) as u32;
    let max_off = SIFT_TBL_ROWS_PER_VBLOCK as u32;
    if on < 1 || on > max_off || ox < 1 || ox > max_off || tid_max < tid_min {
        return false;
    }
    let span = if vn == vx {
        (ox - on + 1) as u64
    } else {
        (max_off - on + 1) as u64 + (vx - vn - 1) * (max_off as u64) + (ox as u64)
    };
    span == nrows as u64
}

/// Marks the `[lo, hi]` offsets of `vb` covered by a dense granule `[tid_min, tid_max]`
/// into `seen[0..SIFT_TBL_OFFMASK_WORDS]`.
pub fn mark_dense_vblock_seen(
    tid_min: u64,
    tid_max: u64,
    vb: u32,
    seen: &mut [u64; SIFT_TBL_OFFMASK_WORDS],
) {
    let vn = tid_min >> 16;
    let vx = tid_max >> 16;
    let vb64 = u64::from(vb);
    if vb64 < vn || vb64 > vx {
        return;
    }
    let lo = if vb64 == vn {
        (tid_min & 0xFFFF) as u32
    } else {
        1
    };
    let hi = if vb64 == vx {
        (tid_max & 0xFFFF) as u32
    } else {
        u32::from(SIFT_TBL_ROWS_PER_VBLOCK)
    };
    for bit in lo.saturating_sub(1)..hi {
        let w = (bit / 64) as usize;
        if w < SIFT_TBL_OFFMASK_WORDS {
            seen[w] |= 1u64 << (bit % 64);
        }
    }
}

// ============================================================================
// 2. Orphan Batch Admitted Set & VM Clear-Range Planner (`vm/pg_bridge.c`)
// ============================================================================

/// Admitted TID set capping orphan index reaping (`SiftVacOrphanBatch`).
#[derive(Clone, Debug)]
pub struct F2OrphanBatch {
    pub limit: u64,
    pub deferred: bool,
    admitted: HashSet<u64>,
}

impl F2OrphanBatch {
    #[must_use]
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            deferred: false,
            admitted: HashSet::new(),
        }
    }

    pub fn take(&mut self, tid: u64) -> bool {
        if self.limit == u64::MAX {
            return true;
        }
        if self.admitted.contains(&tid) {
            return true;
        }
        if (self.admitted.len() as u64) >= self.limit {
            self.deferred = true;
            return false;
        }
        self.admitted.insert(tid);
        true
    }
}

/// Computes the bitmask of VM lock stripes touched by merged `[lo, hi]` ranges.
#[must_use]
pub fn vm_clear_ranges_stripe_mask(ranges: &[(u32, u32)]) -> u32 {
    let mut mask = 0u32;
    for &(lo, hi) in ranges {
        let from = u64::from(lo) / SIFT_VM_BLOCKS_PER_WORD;
        let count =
            (u64::from(hi) / SIFT_VM_BLOCKS_PER_WORD - from + 1).min(SIFT_VM_LOCK_SLOTS as u64);
        for w in 0..count {
            let stp = ((from + w) % (SIFT_VM_LOCK_SLOTS as u64)) as u32;
            mask |= 1u32 << stp;
        }
    }
    mask
}

/// Groups merged `[lo, hi]` clear ranges into per-VM-page `(base, words[1021])` batches.
#[must_use]
pub fn vm_clear_ranges_page_batches(
    ranges: &[(u32, u32)],
) -> Vec<(u64, [u64; SIFT_VM_WORDS_PER_PAGE])> {
    let mut out = Vec::new();
    let mut next = 0u64;
    let mut first = 0usize;
    while first < ranges.len() {
        let start = next.max(u64::from(ranges[first].0));
        let base = (start / SIFT_VM_BLOCKS_PER_PAGE) * SIFT_VM_BLOCKS_PER_PAGE;
        let end = base + SIFT_VM_BLOCKS_PER_PAGE;
        let mut words = [0u64; SIFT_VM_WORDS_PER_PAGE];
        for &(lo, hi) in &ranges[first..] {
            if u64::from(lo) >= end {
                break;
            }
            vm_words_mark(&mut words, base, u64::from(lo), u64::from(hi));
        }
        out.push((base, words));
        next = end;
        while first < ranges.len() && u64::from(ranges[first].1) < next {
            first += 1;
        }
    }
    out
}

// ============================================================================
// 3. Table Utility DDL Option & Statement Classifiers (`src/table/pg_ext.c`)
// ============================================================================

/// Result of classifying one `DefElem` in `ALTER INDEX ... SET/RESET (...)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AlterIdxOptEval {
    pub is_maint: bool,
    pub sets_rebind: bool,
    pub sets_def: bool,
    /// `0` = none, `1` = `ShareRowExclusiveLock`, `2` = `AccessExclusiveLock`.
    pub track_changes_lock: i32,
}

/// Classifies one option name & optional string value for `alter_index_options_c`.
#[must_use]
pub fn classify_alter_index_opt(
    name: &str,
    arg_val: Option<&str>,
    is_maint: bool,
) -> AlterIdxOptEval {
    if is_maint {
        return AlterIdxOptEval {
            is_maint: true,
            ..Default::default()
        };
    }
    let is_base = name == "base";
    let track_changes_lock = if name == "track_changes" {
        if arg_val == Some("off") { 2 } else { 1 }
    } else {
        0
    };
    let sets_def = !is_base && name != "refresh" && name != "populate";
    AlterIdxOptEval {
        is_maint: false,
        sets_rebind: is_base,
        sets_def,
        track_changes_lock,
    }
}
