#![forbid(unsafe_code)]

//! Safe Rust engines for:
//! - Format 2 vacuum external 2-way merge sort & stray interval tree (`src/table/f2/vac_runs_host.c`),
//! - Format 2 rewrite dead-version sorter/splitter & validate-index presence bitmap (`src/table/f2/dml_pg.c`),
//! - Format 2 parallel scan image queue, validate-parts sliding window, and wide-blob tag scan (`src/table/f2/scan_pg.c`),
//! - Format 2 path-ready cache & col-remap planner (`src/table/f2/aux_pg.c`).

use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use std::collections::{HashMap, HashSet};

use crate::vac_order::{SIFT_COMPACT_STRAY_BYTES, SIFT_VAC_BOUND_BYTES};
use crate::vm_plan::SIFT_TBL_ROWS_PER_VBLOCK;

pub use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};

// ============================================================================
// 1. Vacuum External 2-Way Merge Sort & Stray Interval Tree (`vac_runs_host.c`)
// ============================================================================

/// Sort key matching `SiftVacKey` (`src/table/f2/vac_runs.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VacSortKey {
    pub xid: u64,
    pub gen_id: u64,
    pub part_xid: u64,
    pub part_gen: u64,
    pub lo: [u8; SIFT_VAC_BOUND_BYTES],
}

impl Default for VacSortKey {
    fn default() -> Self {
        Self { xid: 0, gen_id: 0, part_xid: 0, part_gen: 0, lo: [0; SIFT_VAC_BOUND_BYTES] }
    }
}

impl VacSortKey {
    /// Whether the part goes with the larger part whose generation it carries.
    const fn is_attached(&self) -> bool {
        self.gen_id != self.part_gen
    }

    #[must_use]
    pub fn cmp_order(&self, other: &Self, by_key: bool) -> core::cmp::Ordering {
        if by_key {
            self.lo
                .cmp(&other.lo)
                .then_with(|| self.part_xid.cmp(&other.part_xid))
                .then_with(|| self.part_gen.cmp(&other.part_gen))
        } else {
            self.xid
                .cmp(&other.xid)
                .then_with(|| self.gen_id.cmp(&other.gen_id))
                .then_with(|| self.is_attached().cmp(&other.is_attached()))
                .then_with(|| self.part_xid.cmp(&other.part_xid))
                .then_with(|| self.part_gen.cmp(&other.part_gen))
        }
    }
}

/// Covering key interval in the stray interval tree (`StrayRange`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StrayRangeNode {
    pub lo: [u8; SIFT_VAC_BOUND_BYTES],
    pub hi: [u8; SIFT_VAC_BOUND_BYTES],
    pub live: bool,
}

impl Default for StrayRangeNode {
    fn default() -> Self {
        Self { lo: [0; SIFT_VAC_BOUND_BYTES], hi: [0; SIFT_VAC_BOUND_BYTES], live: false }
    }
}

impl StrayRangeNode {
    #[must_use]
    pub fn cover(left: Self, right: Self) -> Self {
        match (left.live, right.live) {
            (false, false) => Self::default(),
            (true, false) => left,
            (false, true) => right,
            (true, true) => Self {
                lo: if left.lo <= right.lo { left.lo } else { right.lo },
                hi: if left.hi >= right.hi { left.hi } else { right.hi },
                live: true,
            },
        }
    }

    #[must_use]
    pub fn overlaps(&self, host: Option<(&[u8; SIFT_VAC_BOUND_BYTES], &[u8; SIFT_VAC_BOUND_BYTES])>) -> bool {
        if !self.live {
            return false;
        }
        match host {
            None => true,
            Some((hlo, hhi)) => &self.lo <= hhi && &self.hi >= hlo,
        }
    }
}

/// What the merge needs to know of an item.
#[derive(Copy, Clone, Debug)]
pub struct VacItemMeta {
    pub nbytes: u64,
    pub key: VacSortKey,
    pub key_hi: [u8; SIFT_VAC_BOUND_BYTES],
}

/// Storage for the items of the merge, by handles that are never zero.
pub trait VacSpoolHost {
    type Err;
    type Item: Copy;

    fn pool_open(&mut self) -> Result<usize, Self::Err>;
    fn spool_close(&mut self, sp: usize) -> Result<(), Self::Err>;
    fn spool_rewind(&mut self, sp: usize) -> Result<(), Self::Err>;
    fn spool_len_items(&mut self, sp: usize) -> Result<u64, Self::Err>;
    fn spool_seek_item(&mut self, sp: usize, idx: u64) -> Result<(), Self::Err>;
    fn spool_read_item(&mut self, sp: usize) -> Result<(Self::Item, VacItemMeta), Self::Err>;
    /// Writes the item with this transaction and generation instead of its own.
    fn spool_write_item(&mut self, sp: usize, item: &Self::Item, xid: u64, gen_id: u64) -> Result<(), Self::Err>;
    fn check_interrupts(&mut self) -> Result<(), Self::Err>;
    fn log_merge_passes(&mut self, passes: u32) -> Result<(), Self::Err>;
    fn log_host_attached(&mut self, gen_id: u64, attached: u64) -> Result<(), Self::Err>;
    fn log_total_attached(&mut self, strays: u64, attached: u64) -> Result<(), Self::Err>;
    fn tree_open(&mut self, nnodes: u64) -> Result<usize, Self::Err>;
    fn tree_close(&mut self, handle: usize) -> Result<(), Self::Err>;
    fn tree_read(&mut self, handle: usize, idx: u64) -> Result<StrayRangeNode, Self::Err>;
    fn tree_write(&mut self, handle: usize, idx: u64, node: StrayRangeNode) -> Result<(), Self::Err>;
}

#[derive(Copy, Clone, Debug, Default)]
pub struct VacRunStream {
    pub file: [usize; 2],
    pub runs: u32,
    pub by_key: bool,
    pub last: VacSortKey,
}

impl VacRunStream {
    pub fn append<H: VacSpoolHost>(&mut self, host: &mut H, item: &H::Item, key: VacSortKey) -> Result<(), H::Err> {
        if self.runs == 0 || self.last.cmp_order(&key, self.by_key).is_gt() {
            self.runs += 1;
        }
        let i = ((self.runs - 1) % 2) as usize;
        if self.file[i] == 0 {
            self.file[i] = host.pool_open()?;
        }
        host.spool_write_item(self.file[i], item, key.xid, key.gen_id)?;
        self.last = key;
        Ok(())
    }

    pub(crate) fn finish_sort<H: VacSpoolHost>(&mut self, host: &mut H) -> Result<usize, H::Err> {
        let mut passes = 0u32;
        while self.runs > 1 {
            *self = self.merge_pass(host)?;
            passes += 1;
        }
        host.log_merge_passes(passes)?;
        if self.file[0] != 0 {
            host.spool_rewind(self.file[0])?;
        }
        Ok(self.file[0])
    }

    /// Merges each run of one file with the run at the same position of the other.
    fn merge_pass<H: VacSpoolHost>(&self, host: &mut H) -> Result<Self, H::Err> {
        let mut out = Self { by_key: self.by_key, ..Default::default() };
        let mut left = [0u64; 2];
        let mut heads = [None, None];
        for i in 0..2 {
            host.spool_rewind(self.file[i])?;
            left[i] = host.spool_len_items(self.file[i])?;
            if left[i] > 0 {
                heads[i] = Some(host.spool_read_item(self.file[i])?);
                left[i] -= 1;
            }
        }
        while heads.iter().any(Option::is_some) {
            host.check_interrupts()?;
            let mut in_run = [true; 2];
            loop {
                let pick = match [0, 1].map(|i| heads[i].as_ref().filter(|_| in_run[i])) {
                    [None, None] => break,
                    [Some(_), None] => 0,
                    [None, Some(_)] => 1,
                    [Some((_, a)), Some((_, b))] => usize::from(a.key.cmp_order(&b.key, self.by_key).is_gt()),
                };
                let Some((item, meta)) = heads[pick].take() else { break };
                out.append(host, &item, meta.key)?;
                if left[pick] > 0 {
                    let next = host.spool_read_item(self.file[pick])?;
                    left[pick] -= 1;
                    in_run[pick] = meta.key.cmp_order(&next.1.key, self.by_key).is_le();
                    heads[pick] = Some(next);
                }
            }
        }
        host.spool_close(self.file[0])?;
        host.spool_close(self.file[1])?;
        Ok(out)
    }
}

fn build_stray_tree<H: VacSpoolHost>(
    host: &mut H,
    parts_sp: usize,
    tree_h: usize,
    first: u64,
    n: u64,
) -> Result<StrayRangeNode, H::Err> {
    let range = if n == 1 {
        let (_, m) = host.spool_read_item(parts_sp)?;
        StrayRangeNode { lo: m.key.lo, hi: m.key_hi, live: true }
    } else {
        let l = build_stray_tree(host, parts_sp, tree_h, first, n / 2)?;
        let r = build_stray_tree(host, parts_sp, tree_h, first + 2 * (n / 2) - 1, n - n / 2)?;
        StrayRangeNode::cover(l, r)
    };
    host.tree_write(tree_h, first + 2 * n - 2, range)?;
    Ok(range)
}

fn attach_stray_tree<H: VacSpoolHost>(
    host: &mut H,
    parts_sp: usize,
    tree_h: usize,
    grouped: &mut VacRunStream,
    attached: &mut u64,
    host_info: Option<(u64, u64, &[u8; SIFT_VAC_BOUND_BYTES], &[u8; SIFT_VAC_BOUND_BYTES])>,
    first: u64,
    start: u64,
    n: u64,
) -> Result<StrayRangeNode, H::Err> {
    let root = first + 2 * n - 2;
    let mut range = host.tree_read(tree_h, root)?;
    if !range.overlaps(host_info.map(|(_, _, lo, hi)| (lo, hi))) {
        return Ok(range);
    }
    if n == 1 {
        host.spool_seek_item(parts_sp, start)?;
        let (item, mut m) = host.spool_read_item(parts_sp)?;
        if let Some((hxid, hgen, _, _)) = host_info {
            *attached += 1;
            m.key.xid = hxid;
            m.key.gen_id = hgen;
        }
        grouped.append(host, &item, m.key)?;
        range.live = false;
    } else {
        let l = attach_stray_tree(host, parts_sp, tree_h, grouped, attached, host_info, first, start, n / 2)?;
        let r = attach_stray_tree(
            host,
            parts_sp,
            tree_h,
            grouped,
            attached,
            host_info,
            first + 2 * (n / 2) - 1,
            start + n / 2,
            n - n / 2,
        )?;
        range = StrayRangeNode::cover(l, r);
    }
    host.tree_write(tree_h, root, range)?;
    Ok(range)
}

/// Merges the runs into one, with each small part next to the larger part it overlaps.
pub fn vac_runs_finish_engine<H: VacSpoolHost>(
    host: &mut H,
    mut runs: VacRunStream,
    mixed: bool,
) -> Result<usize, H::Err> {
    let ordered = runs.finish_sort(host)?;
    if !mixed {
        return Ok(ordered);
    }
    let mut strays = VacRunStream { by_key: true, ..Default::default() };
    let n_ord = host.spool_len_items(ordered)?;
    for _ in 0..n_ord {
        let (item, m) = host.spool_read_item(ordered)?;
        if m.nbytes < SIFT_COMPACT_STRAY_BYTES {
            strays.append(host, &item, m.key)?;
        }
    }
    let parts_sp = strays.finish_sort(host)?;
    let n = host.spool_len_items(parts_sp)?;
    let tree_h = host.tree_open(2 * n - 1)?;
    let _ = build_stray_tree(host, parts_sp, tree_h, 0, n)?;
    host.spool_rewind(ordered)?;
    let mut grouped = VacRunStream::default();
    let mut attached = 0u64;
    for _ in 0..n_ord {
        host.check_interrupts()?;
        let (item, m) = host.spool_read_item(ordered)?;
        if m.nbytes >= SIFT_COMPACT_STRAY_BYTES {
            let prev = attached;
            grouped.append(host, &item, m.key)?;
            let _ = attach_stray_tree(
                host,
                parts_sp,
                tree_h,
                &mut grouped,
                &mut attached,
                Some((m.key.xid, m.key.gen_id, &m.key.lo, &m.key_hi)),
                0,
                0,
                n,
            )?;
            if attached != prev {
                host.log_host_attached(m.key.gen_id, attached - prev)?;
            }
        }
    }
    let _ = attach_stray_tree(host, parts_sp, tree_h, &mut grouped, &mut attached, None, 0, 0, n)?;
    host.log_total_attached(n, attached)?;
    host.spool_close(ordered)?;
    host.spool_close(parts_sp)?;
    host.tree_close(tree_h)?;
    grouped.finish_sort(host)
}

// ============================================================================
// 2. Rewrite Dead-Version Sorter & Presence Bitmap (`dml_pg.c`)
// ============================================================================

/// Increments a 40-byte big-endian key bound by 1 (`rw_write_dels`). Returns `false` on overflow.
pub fn increment_bound_key(key: &mut [u8; SIFT_VAC_BOUND_BYTES]) -> bool {
    for b in key.iter_mut().rev() {
        *b = b.wrapping_add(1);
        if *b != 0 {
            return true;
        }
    }
    false
}

/// Computes `ValidateIndexState` window step & presence-bitmap presence check (`dml_pg.c`).
#[derive(Clone, Debug, Default)]
pub struct F2ValidateBitmap {
    pub step: u64,
    pub bits: Vec<u8>,
}

impl F2ValidateBitmap {
    #[must_use]
    pub fn new(nb: u64, budget_bytes: usize) -> Self {
        let rpv = u64::from(SIFT_TBL_ROWS_PER_VBLOCK);
        let step = ((budget_bytes as u64).saturating_mul(8) / rpv).min(nb).max(1);
        let bytes = (step.saturating_mul(rpv).div_ceil(8)) as usize;
        Self { step, bits: vec![0u8; bytes] }
    }

    pub fn clear(&mut self) {
        self.bits.fill(0);
    }

    pub fn mark(&mut self, blk: u32, off: u16, from_blk: u64) {
        let bt = u64::from(blk).saturating_sub(from_blk) * u64::from(SIFT_TBL_ROWS_PER_VBLOCK)
            + u64::from(off.saturating_sub(1));
        let idx = (bt / 8) as usize;
        if idx < self.bits.len() {
            self.bits[idx] |= 1u8 << (bt % 8);
        }
    }

    #[must_use]
    pub fn is_set(&self, blk: u32, off: u16, from_blk: u64) -> bool {
        let bt = u64::from(blk).saturating_sub(from_blk) * u64::from(SIFT_TBL_ROWS_PER_VBLOCK)
            + u64::from(off.saturating_sub(1));
        let idx = (bt / 8) as usize;
        idx < self.bits.len() && (self.bits[idx] & (1u8 << (bt % 8))) != 0
    }
}

// ============================================================================
// 3. Parallel Scan Image Queue, Validate Parts & Path-Ready Set (`scan_pg.c`, `aux_pg.c`)
// ============================================================================

/// Backend-local queue of `ParImage` pointers across subtransactions (`scan_pg.c`).
#[derive(Clone, Debug, Default)]
pub struct F2ParImageQueue {
    items: Vec<(u32, u32, usize)>, // (relid, subid, ptr)
}

impl F2ParImageQueue {
    pub fn push(&mut self, relid: u32, subid: u32, ptr: usize) {
        self.items.push((relid, subid, ptr));
    }

    pub fn take_rel(&mut self, relid: u32) -> Option<usize> {
        let pos = self.items.iter().position(|&(r, _, _)| r == relid)?;
        Some(self.items.remove(pos).2)
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn on_subxact(&mut self, is_commit: bool, subid: u32, parent: u32) -> Vec<usize> {
        if is_commit {
            for item in &mut self.items {
                if item.1 == subid {
                    item.1 = parent;
                }
            }
            return Vec::new();
        }
        let mut aborted = Vec::new();
        self.items.retain(|&(_, s, p)| {
            if s == subid {
                aborted.push(p);
                false
            } else {
                true
            }
        });
        aborted
    }
}

/// Checks whether a byte slice of column tags contains any `SIFT_COLTAG_WIDE_BLOB`.
#[must_use]
pub fn tags_has_wide_blob(tags: &[u8]) -> bool {
    tags.contains(&SIFT_COLTAG_WIDE_BLOB)
}

/// Counts set bits across `sel[0..ceil(nrows/64)]` (`sift_r3_pr_rows_try`).
#[must_use]
pub fn sel_popcount(sel: &[u64], nrows: u16) -> u16 {
    let nw = usize::from(nrows).div_ceil(64).min(sel.len());
    sel[..nw].iter().map(|w| w.count_ones() as u16).sum()
}

/// Per-store set of part generations verified as having all declared path columns (`aux_pg.c`).
#[derive(Clone, Debug, Default)]
pub struct F2PathReadyRegistry {
    stores: HashMap<usize, HashSet<u64>>,
}

impl F2PathReadyRegistry {
    #[must_use]
    pub fn contains(&self, store: usize, gen_id: u64) -> bool {
        self.stores.get(&store).is_some_and(|set| set.contains(&gen_id))
    }

    pub fn insert(&mut self, store: usize, gen_id: u64) {
        self.stores.entry(store).or_default().insert(gen_id);
    }

    pub fn drop_store(&mut self, store: usize) {
        self.stores.remove(&store);
    }
}
