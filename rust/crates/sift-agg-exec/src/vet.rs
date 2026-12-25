//! Heap visibility vetting (`VetState`, `HeapVisibility`, TID-range masking).
//!
//! Mirrors `src/agg/vet.h` and `src/agg/vet.c`:
//! - Pages marked all-visible in the visibility map skip per-tuple heap fetches
//!   unless the caller's visibility fence (`vm_trusted`) reports invalidation.
//! - Rows on non-all-visible pages are vetted via `HeapVisibility::fetch_visible(tid)`.
//! - `tid_range_mask` checks HOT-chain block boundaries against `[lo, hi)`.

use std::collections::{HashMap, HashSet};

use sift_vec::BatchSel;

use crate::stats::{ScanStats, VetWhy};

/// Extracts the 32-bit block number from a packed 48-bit TID (`(blk << 16) | off`).
#[inline]
pub const fn tid_block(tid: u64) -> u32 {
    (tid >> 16) as u32
}

/// Extracts the 16-bit item offset from a packed 48-bit TID (`(blk << 16) | off`).
#[inline]
pub const fn tid_offset(tid: u64) -> u16 {
    (tid & 0xFFFF) as u16
}

/// Packs `(block, offset)` into a 48-bit TID key.
#[inline]
pub const fn pack_tid(block: u32, offset: u16) -> u64 {
    ((block as u64) << 16) | (offset as u64)
}

/// Safe abstraction over PostgreSQL's visibility map + `table_index_fetch_tuple`.
pub trait HeapVisibility: core::fmt::Debug {
    /// Returns `true` if `blkno` is currently all-visible to the active snapshot.
    fn is_all_visible(&self, blkno: u32) -> bool;

    /// Fetches the heap tuple at `tid` and returns the visible version's CTID
    /// (`Some(visible_ctid)` if visible, `None` if dead/invisible to the snapshot).
    fn fetch_visible(&self, tid: u64) -> Option<u64>;

    /// Optional fence checked after VM lookup; returning `false` invalidates cached VM trust
    /// and forces explicit heap fetches for the batch.
    fn vm_trusted(&self) -> bool {
        true
    }
}

/// Pure-Rust in-memory [`HeapVisibility`] double for deterministic testing.
#[derive(Clone, Debug, Default)]
pub struct MemVisibility {
    pub all_visible_blocks: HashSet<u32>,
    /// Maps index TID -> `Some(visible_ctid)` (supports HOT chains where visible CTID differs).
    pub visible_tids: HashMap<u64, u64>,
    /// When `true`, any TID not in `dead_tids` is treated as visible with `ctid == tid`.
    pub default_visible: bool,
    pub dead_tids: HashSet<u64>,
    pub trusted: bool,
}

impl MemVisibility {
    pub fn new(default_visible: bool) -> Self {
        Self {
            all_visible_blocks: HashSet::new(),
            visible_tids: HashMap::new(),
            default_visible,
            dead_tids: HashSet::new(),
            trusted: true,
        }
    }

    pub fn mark_all_visible(&mut self, blkno: u32) {
        self.all_visible_blocks.insert(blkno);
    }

    pub fn mark_dead(&mut self, tid: u64) {
        self.dead_tids.insert(tid);
        self.visible_tids.remove(&tid);
    }

    pub fn map_hot_tid(&mut self, root_tid: u64, visible_ctid: u64) {
        self.dead_tids.remove(&root_tid);
        self.visible_tids.insert(root_tid, visible_ctid);
    }
}

impl HeapVisibility for MemVisibility {
    fn is_all_visible(&self, blkno: u32) -> bool {
        self.all_visible_blocks.contains(&blkno)
    }

    fn fetch_visible(&self, tid: u64) -> Option<u64> {
        if self.dead_tids.contains(&tid) {
            return None;
        }
        if let Some(&ctid) = self.visible_tids.get(&tid) {
            return Some(ctid);
        }
        if self.default_visible {
            Some(tid)
        } else {
            None
        }
    }

    fn vm_trusted(&self) -> bool {
        self.trusted
    }
}

/// Stateful per-scan heap visibility vetter caching the last checked VM block.
#[derive(Clone, Debug, Default)]
pub struct VetState {
    cached_vm_blk: Option<u32>,
    cached_vm_vis: bool,
    pub has_heap: bool,
}

impl VetState {
    pub const fn new(has_heap: bool) -> Self {
        Self {
            cached_vm_blk: None,
            cached_vm_vis: false,
            has_heap,
        }
    }

    /// Computes the vetting reason for a part or L0 write-buffer batch (`sift_agg_vet_why`).
    #[inline]
    pub const fn why(visible: bool, of_part: bool) -> VetWhy {
        if visible {
            VetWhy::None
        } else if of_part {
            VetWhy::Unsettled
        } else {
            VetWhy::L0Slab
        }
    }

    /// Resets the single-block VM cache (e.g. on rescan).
    pub const fn reset(&mut self) {
        self.cached_vm_blk = None;
        self.cached_vm_vis = false;
    }

    /// Vets active rows of `bs` against `vis` using `tids[off + r]`.
    ///
    /// Clears bits in `bs.mask` for dead rows, updates `bs.n_active`/`bs.all_active`,
    /// records telemetry in `stats`, and returns the surviving active row count.
    pub(crate) fn vet_tuple_batch<V: HeapVisibility>(
        &mut self,
        vis: &V,
        batch: &mut crate::step::TupleBatch,
        why: VetWhy,
        stats: &mut ScanStats,
    ) -> u16 {
        if let Some(tids) = batch.tids.as_deref() {
            self.vet_mask(vis, tids, 0, why, &mut batch.sel, stats)
        } else {
            batch.sel.n_active
        }
    }

    fn run_vet_pass(
        bs: &mut BatchSel,
        tids: &[u64],
        off: usize,
        why: VetWhy,
        stats: &mut ScanStats,
        mut check_row: impl FnMut(u64, u32, &mut VetCounters) -> bool,
    ) -> u16 {
        let mut c = VetCounters::default();
        let active_rows: Vec<u16> = bs.iter().collect();
        for r in active_rows {
            let Some(&tid) = tids.get(off + usize::from(r)) else {
                bs.mask.clear(usize::from(r));
                c.dead += 1;
                continue;
            };
            if !check_row(tid, tid_block(tid), &mut c) {
                bs.mask.clear(usize::from(r));
            }
        }
        let new_mask = bs.mask;
        crate::step::apply_sel_mask(bs, new_mask);
        stats.note_vet(why, c.checked, c.dead, c.blocks);
        bs.n_active
    }

    pub fn vet_mask<V: HeapVisibility>(
        &mut self,
        vis: &V,
        tids: &[u64],
        off: usize,
        why: VetWhy,
        bs: &mut BatchSel,
        stats: &mut ScanStats,
    ) -> u16 {
        if !self.has_heap || why == VetWhy::None || bs.is_empty() {
            return bs.n_active;
        }
        let trusted = vis.vm_trusted();
        let eff_why = if trusted { why } else { VetWhy::FenceBroken };
        Self::run_vet_pass(bs, tids, off, eff_why, stats, |tid, blk, c| {
            if trusted {
                let is_vis = if self.cached_vm_blk == Some(blk) {
                    self.cached_vm_vis
                } else {
                    let v = vis.is_all_visible(blk);
                    self.cached_vm_blk = Some(blk);
                    self.cached_vm_vis = v;
                    v
                };
                if is_vis {
                    return true;
                }
            }
            c.note_fetch(blk);
            if vis.fetch_visible(tid).is_none() {
                c.dead += 1;
                return false;
            }
            true
        })
    }

    /// Filters active rows of `bs` to those whose visible CTID lies in `[lo, hi)`
    /// (`sift_agg_tid_mask`).
    ///
    /// Blocks strictly inside `(tid_block(lo), tid_block(hi))` pass without fetching
    /// when `has_heap` is false or all-visible; boundary blocks are fetched to resolve
    /// HOT-chain target CTIDs.
    #[allow(clippy::too_many_arguments)]
    pub fn tid_range_mask<V: HeapVisibility>(
        &mut self,
        vis: &V,
        lo: u64,
        hi: u64,
        tids: &[u64],
        off: usize,
        bs: &mut BatchSel,
        stats: &mut ScanStats,
    ) -> u16 {
        if bs.is_empty() {
            return 0;
        }
        let lo_blk = tid_block(lo);
        let hi_blk = tid_block(hi);
        let trusted = vis.vm_trusted();
        let has_heap = self.has_heap;
        Self::run_vet_pass(bs, tids, off, VetWhy::TidRange, stats, |tid, blk, c| {
            if blk < lo_blk || blk > hi_blk {
                return false;
            }
            if !has_heap {
                return tid >= lo && tid < hi;
            }
            if blk > lo_blk && blk < hi_blk && trusted && vis.is_all_visible(blk) {
                return true;
            }
            c.note_fetch(blk);
            match vis.fetch_visible(tid) {
                Some(ctid) => ctid >= lo && ctid < hi,
                None => {
                    c.dead += 1;
                    false
                }
            }
        })
    }
}

#[derive(Default)]
struct VetCounters {
    checked: u64,
    dead: u64,
    blocks: u64,
    last_blk: Option<u32>,
}

impl VetCounters {
    #[inline]
    fn note_fetch(&mut self, blk: u32) {
        self.checked += 1;
        if self.last_blk != Some(blk) {
            self.blocks += 1;
            self.last_blk = Some(blk);
        }
    }
}
