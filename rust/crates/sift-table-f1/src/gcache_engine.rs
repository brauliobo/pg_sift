#![forbid(unsafe_code)]

//! Format 1 per-relation group cache (`schema_of`, `VerGroup`, `PathWbuf`,
//! `fetch_scan` LRU), sealed write-buffer promotion state (`F1FateMemo`),
//! and direct-to-group bulk rewrite state (`F1BulkState`).

use sift_abi::xid::xid_is_normal;
use std::collections::{HashMap, HashSet};

use crate::mvcc::VerSum;

pub const SIFT_TBL_FETCH_SCANS: usize = 256;
pub const SIFT_TBL_MAX_WBUF_PAGES: usize = 1024;
pub const SIFT_TBL_MAX_OFF: u64 = 291;
pub const SIFT_SB_PAGES: u64 = 256;
pub const SIFT_DIR_POLICY_MAX: usize = 1024;
pub const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub const SIFT_TBL_REC_SPEC: u16 = 0x0002;

/// Cached unit superblock list and version summaries for one unfrozen group.
#[derive(Clone, Debug, Default)]
pub struct F1VerGroup {
    pub gen_id: u64,
    pub sbs: Vec<u32>,
    pub sums: Vec<VerSum>,
}

/// Cached per-write-buffer JSONB path overflow / jnull flags (`PathWbuf`).
#[derive(Clone, Debug)]
pub struct F1PathWbuf {
    pub seen: Vec<u16>,
    pub ovf: Vec<bool>,
    pub jnull: Vec<bool>,
}

impl F1PathWbuf {
    #[must_use]
    pub fn new(ncols: usize) -> Self {
        Self {
            seen: vec![u16::MAX; SIFT_TBL_MAX_WBUF_PAGES],
            ovf: vec![false; ncols],
            jnull: vec![false; ncols],
        }
    }
}

/// One cached point-fetch `SiftTblGroupScan` entry in the 256-slot LRU.
#[derive(Copy, Clone, Debug)]
pub struct F1FetchSlot {
    pub scan_ptr: usize,
    pub cache_sb: u32,
    pub used: u64,
}

/// Unified per-relation Format 1 cache.
#[derive(Debug)]
pub struct F1GroupCache {
    pub schemas_by_gen: HashMap<u64, usize>,
    pub schemas_by_hash: HashMap<u64, usize>,
    pub ver_groups: HashMap<u64, F1VerGroup>,
    pub path_key: Option<u64>,
    pub path_ncols: usize,
    pub path_wbuf: HashMap<u64, F1PathWbuf>,
    pub fetch_slots: Vec<Option<F1FetchSlot>>,
    pub fetch_clock: u64,
    pub fetch_version: u32,
    pub fetch_xmin: u32,
    pub dropped_scans: Vec<usize>,
}

impl Default for F1GroupCache {
    fn default() -> Self {
        Self {
            schemas_by_gen: HashMap::new(),
            schemas_by_hash: HashMap::new(),
            ver_groups: HashMap::new(),
            path_key: None,
            path_ncols: 0,
            path_wbuf: HashMap::new(),
            fetch_slots: vec![None; SIFT_TBL_FETCH_SCANS],
            fetch_clock: 0,
            fetch_version: 0,
            fetch_xmin: 0,
            dropped_scans: Vec::new(),
        }
    }
}

impl F1GroupCache {
    #[must_use]
    pub fn schema_by_gen(&self, gen_id: u64) -> Option<usize> {
        self.schemas_by_gen.get(&gen_id).copied()
    }

    #[must_use]
    pub fn schema_by_hash(&self, hash: u64) -> Option<usize> {
        self.schemas_by_hash.get(&hash).copied()
    }

    pub fn insert_schema(&mut self, gen_id: u64, hash: u64, schema_ptr: usize) {
        self.schemas_by_gen.insert(gen_id, schema_ptr);
        self.schemas_by_hash.entry(hash).or_insert(schema_ptr);
    }

    #[must_use]
    pub fn ver_group(&self, gen_id: u64) -> Option<&F1VerGroup> {
        self.ver_groups.get(&gen_id)
    }

    pub fn insert_ver_group(&mut self, vg: F1VerGroup) {
        self.ver_groups.insert(vg.gen_id, vg);
    }

    pub fn retain_ver_groups(&mut self, live_gens: &[u64]) {
        let keep: HashSet<u64> = live_gens.iter().copied().collect();
        self.ver_groups.retain(|g, _| keep.contains(g));
    }

    /// Checks whether a write-buffer page needs scanning for path overflow/jnull.
    pub fn path_wbuf_needs_page(
        &mut self,
        gen_id: u64,
        page_idx: usize,
        nrows: u16,
        ncols: usize,
    ) -> bool {
        let entry = self
            .path_wbuf
            .entry(gen_id)
            .or_insert_with(|| F1PathWbuf::new(ncols));
        if entry.ovf.len() < ncols {
            entry.ovf.resize(ncols, false);
            entry.jnull.resize(ncols, false);
        }
        if page_idx >= entry.seen.len() {
            return true;
        }
        entry.seen[page_idx] != nrows
    }

    /// Records overflow/jnull flags for a scanned write-buffer page.
    pub fn path_wbuf_finish_page(
        &mut self,
        gen_id: u64,
        page_idx: usize,
        nrows: u16,
        ovf: &[bool],
        jnull: &[bool],
    ) {
        let entry = self
            .path_wbuf
            .entry(gen_id)
            .or_insert_with(|| F1PathWbuf::new(ovf.len()));
        if entry.ovf.len() < ovf.len() {
            entry.ovf.resize(ovf.len(), false);
            entry.jnull.resize(jnull.len(), false);
        }
        if page_idx < entry.seen.len() {
            entry.seen[page_idx] = nrows;
        }
        for (dst, &src) in entry.ovf.iter_mut().zip(ovf.iter()) {
            *dst |= src;
        }
        for (dst, &src) in entry.jnull.iter_mut().zip(jnull.iter()) {
            *dst |= src;
        }
    }

    /// Merges cached overflow/jnull flags for `gen_id` into caller outputs.
    pub fn path_wbuf_merge_into(&self, gen_id: u64, wovf: &mut [bool], wjnull: &mut [bool]) {
        if let Some(entry) = self.path_wbuf.get(&gen_id) {
            for (dst, &src) in wovf.iter_mut().zip(entry.ovf.iter()) {
                *dst |= src;
            }
            for (dst, &src) in wjnull.iter_mut().zip(entry.jnull.iter()) {
                *dst |= src;
            }
        }
    }

    /// Drops cached `PathWbuf` entries whose write buffer generation is no longer live.
    pub fn retain_path_wbuf(&mut self, live_gens: &[u64]) {
        let keep: HashSet<u64> = live_gens.iter().copied().collect();
        self.path_wbuf.retain(|g, _| keep.contains(g));
    }

    /// Checks whether the cached fetch scans stay valid for `(dir_version, tx_xmin)`.
    pub fn fetch_is_valid(
        &mut self,
        dir_version: u32,
        tx_xmin: u32,
        live_dir_version: impl FnOnce() -> u32,
    ) -> bool {
        if tx_xmin == 0 || self.fetch_version != dir_version {
            return false;
        }
        if self.fetch_xmin != tx_xmin {
            if self.fetch_version != live_dir_version() {
                return false;
            }
            self.fetch_xmin = tx_xmin;
        }
        true
    }

    /// Drains all cached fetch slots, returning their scan pointers.
    pub fn fetch_drain_all(&mut self) -> Vec<usize> {
        let mut out = Vec::new();
        for slot in &mut self.fetch_slots {
            if let Some(s) = slot.take() {
                out.push(s.scan_ptr);
            }
        }
        out
    }

    /// Finds an existing cached fetch scan for `sb`, updating its LRU clock.
    pub fn fetch_find_sb(&mut self, sb: u32) -> Option<usize> {
        let mut found = None;
        for (i, slot) in self.fetch_slots.iter().enumerate() {
            if let Some(s) = slot
                && s.cache_sb == sb
            {
                found = Some(i);
            }
        }
        let idx = found?;
        self.fetch_clock = self.fetch_clock.wrapping_add(1);
        if let Some(s) = self.fetch_slots[idx].as_mut() {
            s.used = self.fetch_clock;
            return Some(s.scan_ptr);
        }
        None
    }

    /// Picks a slot to evict or install into (`fetch_fit` logic).
    /// Returns `Err(slot_idx)` to evict an existing slot first, or `Ok(slot_idx)` to use.
    pub fn fetch_pick_slot(
        &self,
        slot_bytes: &[u64; SIFT_TBL_FETCH_SCANS],
        budget: u64,
        begin: bool,
    ) -> Result<usize, usize> {
        let mut total = 0u64;
        let mut free: Option<usize> = None;
        let mut victim: Option<usize> = None;
        let mut oldest_used = u64::MAX;
        for (i, slot) in self.fetch_slots.iter().enumerate() {
            match slot {
                None => {
                    if free.is_none() {
                        free = Some(i);
                    }
                }
                Some(s) => {
                    total = total.saturating_add(slot_bytes[i]);
                    if s.used < oldest_used {
                        oldest_used = s.used;
                        victim = Some(i);
                    }
                }
            }
        }
        if total > budget
            && let Some(v) = victim
        {
            return Err(v);
        }
        if begin {
            Ok(free.or(victim).unwrap_or(0))
        } else {
            Ok(0)
        }
    }

    /// Removes and returns the scan pointer at `idx`, if occupied.
    pub fn fetch_take_slot(&mut self, idx: usize) -> Option<usize> {
        self.fetch_slots
            .get_mut(idx)
            .and_then(Option::take)
            .map(|s| s.scan_ptr)
    }

    /// Installs a newly opened fetch scan into `idx` and updates clock/version/xmin.
    pub fn fetch_install_slot(
        &mut self,
        idx: usize,
        scan_ptr: usize,
        sb: u32,
        dir_version: u32,
        tx_xmin: u32,
    ) {
        self.fetch_clock = self.fetch_clock.wrapping_add(1);
        self.fetch_version = dir_version;
        self.fetch_xmin = tx_xmin;
        if let Some(slot) = self.fetch_slots.get_mut(idx) {
            *slot = Some(F1FetchSlot {
                scan_ptr,
                cache_sb: sb,
                used: self.fetch_clock,
            });
        }
    }

    pub fn push_dropped_scan(&mut self, scan_ptr: usize) {
        self.dropped_scans.push(scan_ptr);
    }

    pub fn sweep_dropped_scans(
        &mut self,
        mut should_free: impl FnMut(usize) -> bool,
    ) -> Vec<usize> {
        let mut freed = Vec::new();
        self.dropped_scans.retain(|&ptr| {
            if should_free(ptr) {
                freed.push(ptr);
                false
            } else {
                true
            }
        });
        freed
    }
}

/// Memoized promotion fate classifier (`FateMemo` in `aux_pg.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct F1FateMemo {
    xmin: u32,
    fate: i32,
    valid: bool,
}

impl F1FateMemo {
    /// Classifies a write-buffer record: `0` = frozen, `1` = drop (dead/aborted), `2` = unfrozen.
    pub fn eval(
        &mut self,
        flags: u16,
        xmin: u32,
        oldest: u32,
        vacuum: bool,
        mut is_aborted: impl FnMut(u32) -> bool,
    ) -> i32 {
        if (flags & SIFT_TBL_REC_DEAD) != 0 || !self.valid || self.xmin != xmin {
            let aborted = xid_is_normal(xmin) && is_aborted(xmin);
            self.fate = promote_fate(flags, xmin, oldest, vacuum, aborted);
            self.xmin = xmin;
            self.valid = (flags & SIFT_TBL_REC_DEAD) == 0;
        }
        self.fate
    }
}

/// Pure fate decision matching `sift_rs_f1_tbl_promote_fate`:
/// `0` = freeze, `1` = discard, `2` = wait / keep unfrozen.
#[must_use]
pub const fn promote_fate(flags: u16, xmin: u32, oldest: u32, vacuum: bool, aborted: bool) -> i32 {
    if (flags & SIFT_TBL_REC_DEAD) != 0 {
        return if vacuum { 1 } else { 2 };
    }
    if !xid_is_normal(xmin) {
        return 0;
    }
    let precedes = (xmin.wrapping_sub(oldest) as i32) < 0;
    if precedes && !aborted { 0 } else { 2 }
}

/// Pass-1 outcome on one write-buffer record during `promote_sealed`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PromoteCheckOutcome {
    Ok,
    MarkUnfrozen,
    MustWait,
}

impl F1FateMemo {
    pub fn check_pass1(
        &mut self,
        flags: u16,
        xmin: u32,
        oldest: u32,
        vacuum: bool,
        pressure: bool,
        is_aborted: impl FnMut(u32) -> bool,
    ) -> PromoteCheckOutcome {
        if self.eval(flags, xmin, oldest, vacuum, is_aborted) != 2 {
            return PromoteCheckOutcome::Ok;
        }
        if !pressure || (flags & (SIFT_TBL_REC_DEAD | SIFT_TBL_REC_SPEC)) != 0 {
            PromoteCheckOutcome::MustWait
        } else {
            PromoteCheckOutcome::MarkUnfrozen
        }
    }
}

/// Pure TID / superblock / segment-cap planner for `SiftTblBulk`.
#[derive(Copy, Clone, Debug, Default)]
pub struct F1BulkPlan {
    pub vbase: u64,
    pub nrows: u64,
    pub cur_sb: u32,
    pub nsegs: usize,
}

impl F1BulkPlan {
    #[must_use]
    pub const fn new(next_vblock: u64) -> Self {
        let aligned = next_vblock.div_ceil(SIFT_SB_PAGES) * SIFT_SB_PAGES;
        Self {
            vbase: aligned,
            nrows: 0,
            cur_sb: (aligned / SIFT_SB_PAGES) as u32,
            nsegs: 0,
        }
    }

    /// Assigns the next `(vblock, off, new_sb, switched_sb)` for one bulk row.
    pub fn next_row(&mut self) -> (u32, u16, u32, bool) {
        let vb = self.vbase + self.nrows / SIFT_TBL_MAX_OFF;
        let off = (self.nrows % SIFT_TBL_MAX_OFF) as u16 + 1;
        let sb = (vb / SIFT_SB_PAGES) as u32;
        let switched = sb != self.cur_sb;
        if switched {
            self.cur_sb = sb;
        }
        self.nrows += 1;
        (vb as u32, off, sb, switched)
    }

    #[must_use]
    pub const fn can_cut_segment(&self) -> bool {
        self.nsegs < SIFT_DIR_POLICY_MAX - 8
    }

    pub fn note_segment_finished(&mut self) {
        self.nsegs += 1;
    }

    #[must_use]
    pub const fn final_next_vblock(&self) -> u64 {
        self.vbase + self.nrows.div_ceil(SIFT_TBL_MAX_OFF)
    }
}

/// Validates and formats `key_order` notice / vacuum decay message strings.
#[must_use]
pub fn format_key_order_first_col(spec: &str) -> &str {
    spec.split(',').next().unwrap_or(spec)
}
