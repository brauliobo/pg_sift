//! Stateful column-delta chain, directory, trail, placement, and flush helpers
//! drained from `src/table/f2/col_delta/{dir_pg,dir_pg_ext,exec_pg,maint_pg,maint_pg_ext,pg_bridge}.c`.

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use std::collections::{HashMap, HashSet};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SIFT_PAGE_SPECIAL_OFFSET};

pub const SIFT_CDDIR_FLAT_PAGES: u32 = 4;
pub const SIFT_COL_DELTA_FOLD_MAX_PAGES: u64 = 16;

pub fn index_max_pages(part_bytes: u64, limit: u32) -> u32 {
    let share = part_bytes / (SIFT_RS_BLCKSZ as u64 * 8);
    share
        .max(2 * SIFT_COL_DELTA_FOLD_MAX_PAGES)
        .min(u64::from(limit)) as u32
}

pub const SIFT_CDPG_SEALED: u16 = 1 << 0;
pub const SIFT_CDPG_LEAVES: u16 = 1 << 3;
pub const SIFT_CDD_FLAG_TID_ONLY: u16 = 1 << 0;

pub const SIFT_CDLA_DIRTY_TIME0: u16 = 1 << 0;
pub const SIFT_CDLA_DIRTY_TIME1: u16 = 1 << 1;
pub const SIFT_CDLA_TID_ONLY: u16 = 1 << 2;
pub const SIFT_CDLA_DIRTY_SCOPE: u16 = 1 << 3;
pub const SIFT_CDLA_INDEXED_DIR: u16 = 1 << 4;

pub const SIFT_XL_CDDIR_DIRTY_T0: u16 = 1 << 2;
pub const SIFT_XL_CDDIR_DIRTY_T1: u16 = 1 << 3;
pub const SIFT_XL_CDDIR_DIRTY_SC: u16 = 1 << 4;
pub const SIFT_XL_CDDIR_LEAVES: u16 = 1 << 5;

pub const SIFT_CDENT_FLAG_SUBXID: u8 = 1 << 0;
pub const SIFT_CDENT_FLAG_NOOP: u8 = 1 << 1;

const PAGE_DATA_OFF: usize = SIFT_PAGE_DATA_OFFSET as usize;
const OPAQUE_GEN_OFF: usize = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;

/// Folds a 64-bit attribute bloom into a 32-bit chain mask (`sift_cd_chain_mask`).
#[inline]
pub const fn cd_chain_mask(bloom: u64) -> u32 {
    (bloom | (bloom >> 32)) as u32
}

/// Widens a 32-bit directory prefix chain mask with a slice of entry blooms.
pub fn cddir_widen_mask(mut mask: u32, blooms: &[u64]) -> u32 {
    for &b in blooms {
        mask |= cd_chain_mask(b);
    }
    mask
}

/// Computes directory entry flags for a column-delta batch (`cddir_entry_of_batch_c`).
#[inline]
pub const fn cddir_entry_flags_of_batch(dir_flags: u16, page_flags: u16) -> u16 {
    let tid_only = if (page_flags & SIFT_CDPG_LEAVES) == 0 {
        SIFT_CDD_FLAG_TID_ONLY
    } else {
        0
    };
    dir_flags | tid_only
}

/// Updates `SiftColDeltaAnchor` fields when applying a CDDIR append to a PartTail page
/// (`cddir_apply_tail` in `dir_pg.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AnchorTailUpdate {
    pub delta_head_blkno: u32,
    pub npages: u16,
    pub flags: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

#[derive(Debug)]
pub struct CddirApplyTailAnchorArgs {
    pub cur_flags: u16,
    pub cur_min_xid: u64,
    pub cur_max_xid: u64,
    pub dblk: u32,
    pub ntot: u32,
    pub rec_flags: u16,
    pub rec_min_xid: u64,
    pub rec_max_xid: u64,
}
pub fn cddir_apply_tail_anchor(
    CddirApplyTailAnchorArgs {
        cur_flags,
        cur_min_xid,
        cur_max_xid,
        dblk,
        ntot,
        rec_flags,
        rec_min_xid,
        rec_max_xid,
    }: CddirApplyTailAnchorArgs,
) -> AnchorTailUpdate {
    let mut flags = cur_flags | SIFT_CDLA_INDEXED_DIR;
    if (rec_flags & SIFT_XL_CDDIR_DIRTY_T0) != 0 {
        flags |= SIFT_CDLA_DIRTY_TIME0;
    }
    if (rec_flags & SIFT_XL_CDDIR_DIRTY_T1) != 0 {
        flags |= SIFT_CDLA_DIRTY_TIME1;
    }
    if (rec_flags & SIFT_XL_CDDIR_DIRTY_SC) != 0 {
        flags |= SIFT_CDLA_DIRTY_SCOPE;
    }
    if (rec_flags & SIFT_XL_CDDIR_LEAVES) != 0 {
        flags &= !SIFT_CDLA_TID_ONLY;
    }
    let min_xid = if rec_min_xid != 0 && (cur_min_xid == 0 || rec_min_xid < cur_min_xid) {
        rec_min_xid
    } else {
        cur_min_xid
    };
    let max_xid = cur_max_xid.max(rec_max_xid);
    AnchorTailUpdate {
        delta_head_blkno: dblk,
        npages: ntot as u16,
        flags,
        min_xid,
        max_xid,
    }
}

/// Strategy selected by `disk_dir_add` for updating a CDDIR head page.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DirAddMode {
    /// Head page is unpublished (allocated in this writer) — mutate in place via generic WAL.
    UnpublishedInPlace,
    /// Head page is published and tail-backed without capture — atomic CDDIR_APPEND + PartTail.
    PublishedTailInPlace,
    /// Head page is published without atomic tail update — copy-on-write new directory page.
    PublishedCow,
}

#[inline]
pub const fn cddir_plan_add_mode(
    head_in_allocs: bool,
    has_capture: bool,
    tail_blk: u32,
) -> DirAddMode {
    if head_in_allocs {
        DirAddMode::UnpublishedInPlace
    } else if !has_capture && tail_blk != INVALID_BLOCK_NUMBER {
        DirAddMode::PublishedTailInPlace
    } else {
        DirAddMode::PublishedCow
    }
}

/// Computes merged `(min_xid, max_xid)` when copy-on-writing a directory page.
#[inline]
pub const fn cddir_cow_xid_bounds(
    old_min: u64,
    old_max: u64,
    add_min: u64,
    add_max: u64,
) -> (u64, u64) {
    let lo = if old_min != 0 && (add_min == 0 || old_min < add_min) {
        old_min
    } else {
        add_min
    };
    let hi = if old_max > add_max { old_max } else { add_max };
    (lo, hi)
}

/// Returns remaining writable byte room on a column-delta data page (`append_in_place_c`).
#[inline]
pub const fn cd_page_append_room(page_flags: u16, page_used: u32) -> u32 {
    if (page_flags & SIFT_CDPG_SEALED) != 0 {
        0
    } else {
        (SIFT_PAGE_PAYLOAD as u32).saturating_sub(page_used)
    }
}

/// Decides whether a new column-delta page should allocate from data FSM rather than
/// meta FSM (`disk_new_page` in `dir_pg_ext.c`).
#[inline]
pub const fn disk_new_page_use_data_alloc(
    is_index: bool,
    total_bytes: u64,
    depth: u16,
    meta_has_spare: bool,
) -> bool {
    if !is_index {
        return false;
    }
    let pages_by_bytes = total_bytes / (SIFT_RS_BLCKSZ as u64);
    let min_pages = if pages_by_bytes > SIFT_CDDIR_FLAT_PAGES as u64 {
        pages_by_bytes
    } else {
        SIFT_CDDIR_FLAT_PAGES as u64
    };
    let meta_limit = if min_pages < SIFT_COL_DELTA_FOLD_MAX_PAGES {
        min_pages
    } else {
        SIFT_COL_DELTA_FOLD_MAX_PAGES
    };
    let d = depth as u64;
    d > meta_limit || (d > SIFT_CDDIR_FLAT_PAGES as u64 && !meta_has_spare)
}

/// Locates `target_part_id` in `part_ids`, checking `hint_idx` first before linear scan
/// (`sift_col_delta_view_tail` in `dir_pg.c`).
pub fn view_tail_find_index(
    part_ids: &[u64],
    hint_idx: Option<usize>,
    target_part_id: u64,
) -> Option<usize> {
    if let Some(i) = hint_idx
        && part_ids.get(i).copied() == Some(target_part_id)
    {
        return Some(i);
    }
    part_ids.iter().position(|&id| id == target_part_id)
}

/// Sorts and deduplicates `u32` block numbers in place, returning the unique count.
pub fn sort_dedup_u32(vals: &mut [u32]) -> usize {
    if vals.len() <= 1 {
        return vals.len();
    }
    vals.sort_unstable();
    let mut write = 1usize;
    for read in 1..vals.len() {
        let v = vals[read];
        if v != vals[write - 1] {
            vals[write] = v;
            write += 1;
        }
    }
    write
}

/// Decodes `SiftColDeltaPageData` link/summary fields from an 8192-byte page.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CdPageSummary {
    pub opaque_gen: u64,
    pub flags: u16,
    pub nentries: u16,
    pub prev_blk: u32,
    pub chain_pages: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

pub fn decode_cd_page_summary(page: &[u8]) -> Option<CdPageSummary> {
    if page.len() < SIFT_RS_BLCKSZ {
        return None;
    }
    let d = &page[PAGE_DATA_OFF..];
    Some(CdPageSummary {
        opaque_gen: u64_at(page, OPAQUE_GEN_OFF),
        flags: u16_at(d, 4),
        nentries: u16_at(d, 6),
        prev_blk: u32_at(d, 12),
        chain_pages: u16_at(d, 18),
        min_xid: u64_at(d, 24),
        max_xid: u64_at(d, 32),
    })
}

/// Per-page metadata in a column-delta maintenance `Trail`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TrailPageMeta {
    pub blk: u32,
    pub first_seq: u32,
    pub nrecords: u32,
}

/// Checks whether a previously opened trail prefix still matches the current
/// block list up through `pre_pages.last()` (`trail_finish` in `maint_pg.c`).
pub fn trail_prefix_blocks_match(blks: &[u32], pre_pages: &[TrailPageMeta]) -> bool {
    if pre_pages.is_empty() || blks.len() < pre_pages.len() {
        return false;
    }
    pre_pages.iter().enumerate().all(|(i, p)| blks[i] == p.blk)
}

/// Checks whether the shared boundary page between `pre` and the new trail
/// kept the same generation and monotonic entry count.
#[inline]
pub const fn trail_prefix_head_matches(
    pre_head_gen: u64,
    pre_last_nrecords: u32,
    cur_gen: u64,
    cur_nentries: u16,
) -> bool {
    cur_gen == pre_head_gen && (cur_nentries as u32) >= pre_last_nrecords
}

/// Returns true when shrinking a column-delta chain saves at least 1/8 of its pages
/// (`shrink_chain` in `gc.h`).
#[inline]
pub const fn trail_should_shrink(src_npages: i32, carry_pages: i32) -> bool {
    if src_npages <= 0 || carry_pages < 0 || carry_pages > src_npages {
        return false;
    }
    (src_npages - carry_pages) * 8 >= src_npages
}

/// Validates that directory replacement during `replace_segment` stays within the retired segment.
#[inline]
pub const fn replace_segment_release_valid(
    nstruct_release: i32,
    t_ndir: i32,
    d_nreplace: i32,
    replace_blk0: u32,
    dir_blk_at_ndir: u32,
) -> bool {
    nstruct_release <= t_ndir
        && (d_nreplace == 0 || (d_nreplace == 1 && replace_blk0 == dir_blk_at_ndir))
}

/// One placed TID target discovered during `fo_carry_plan` (`Placed` in `fold_store.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PlacedRow {
    pub tid: u64,
    pub part_gen: u64,
    pub granule_id: u32,
    pub row: u16,
}

/// Sorts `placed` by `tid`, checks for duplicate TIDs, and maps each sorted `want[i]`
/// to its matching `PlacedRow` (or `None` if absent).
/// Returns `(has_duplicate, matches)`.
pub fn resolve_placed_rows(
    want: &[u64],
    placed: &mut [PlacedRow],
) -> (bool, Vec<Option<PlacedRow>>) {
    sift_host::sort::sort_unstable_by_key(&mut placed[..], |p| p.tid);
    let mut twice = false;
    for i in 1..placed.len() {
        if placed[i].tid == placed[i - 1].tid {
            twice = true;
            break;
        }
    }
    let mut out = Vec::with_capacity(want.len());
    let mut j = 0usize;
    for &w in want {
        while j < placed.len() && placed[j].tid < w {
            j += 1;
        }
        if j < placed.len() && placed[j].tid == w {
            out.push(Some(placed[j]));
            j += 1;
        } else {
            out.push(None);
        }
    }
    (twice, out)
}

/// Checks whether every `pre_live` generation is present in sorted `live` (`fo_commit`).
pub fn all_gens_present_sorted(pre_live: &[u64], live: &[u64]) -> bool {
    pre_live.iter().all(|g| live.binary_search(g).is_ok())
}

/// O(1) TID remap table replacing linear `rm_k`/`rm_v` scan in `cdf_table_fallback`.
#[derive(Clone, Debug, Default)]
pub struct TidRemapMap {
    map: HashMap<u64, u64>,
}

impl TidRemapMap {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn resolve(&self, orig_tid: u64) -> u64 {
        self.map.get(&orig_tid).copied().unwrap_or(orig_tid)
    }

    #[inline]
    pub fn record(&mut self, orig_tid: u64, new_tid: u64) {
        self.map.insert(orig_tid, new_tid);
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Computes the split point in `lo..hi` where `rem` trailing live records begin
/// (`sift_r3_cdf_flush_part_try` in `maint_pg_ext.c`).
pub fn fallback_split_point(
    lo: usize,
    hi: usize,
    mut rem: u32,
    mut has_rec: impl FnMut(usize) -> bool,
) -> usize {
    let mut sp = hi;
    while rem > 0 && sp > lo {
        sp -= 1;
        if has_rec(sp) {
            rem -= 1;
        }
    }
    sp
}

/// Computes encoded stage record flags for `sift_r3_cdi_stage_plan_try`.
#[inline]
pub const fn stage_plan_record_flags(plan_flags: u8, nest_level: i32, nchanged: i32) -> u8 {
    let mut fl = plan_flags;
    if nest_level > 1 {
        fl |= SIFT_CDENT_FLAG_SUBXID;
    }
    if nchanged == 0 {
        fl |= SIFT_CDENT_FLAG_NOOP;
    }
    fl
}

/// Checks whether a staged partition flush needs relocation against `live_gens`.
pub fn partition_gens_cover_all(live_gens: &[u64], rec_gens: &[u64]) -> bool {
    if rec_gens.is_empty() {
        return true;
    }
    let set: HashSet<u64> = live_gens.iter().copied().collect();
    rec_gens.iter().all(|g| set.contains(g))
}

/// Tracks per-generation collectors and max granule IDs during `sift_r3_mc_build_slot_try`.
#[derive(Clone, Debug, Default)]
pub struct McGenTracker<C> {
    gens: Vec<(u64, C, u32)>,
    last_idx: Option<usize>,
}

impl<C> McGenTracker<C> {
    pub fn new() -> Self {
        Self {
            gens: Vec::new(),
            last_idx: None,
        }
    }

    pub fn get_or_insert(
        &mut self,
        part_gen: u64,
        granule_id: u32,
        make: impl FnOnce() -> C,
    ) -> &mut C {
        let idx = if let Some(last) = self.last_idx
            && self.gens.get(last).is_some_and(|e| e.0 == part_gen)
        {
            last
        } else if let Some(pos) = self.gens.iter().position(|e| e.0 == part_gen) {
            self.last_idx = Some(pos);
            pos
        } else {
            let pos = self.gens.len();
            self.gens.push((part_gen, make(), granule_id));
            self.last_idx = Some(pos);
            pos
        };
        if granule_id > self.gens[idx].2 {
            self.gens[idx].2 = granule_id;
        }
        &mut self.gens[idx].1
    }

    pub fn find_and_bump(&mut self, part_gen: u64, granule_id: u32) -> Option<&mut C> {
        let idx = if let Some(last) = self.last_idx
            && self.gens.get(last).is_some_and(|e| e.0 == part_gen)
        {
            last
        } else {
            let pos = self.gens.iter().position(|e| e.0 == part_gen)?;
            self.last_idx = Some(pos);
            pos
        };
        if granule_id > self.gens[idx].2 {
            self.gens[idx].2 = granule_id;
        }
        Some(&mut self.gens[idx].1)
    }

    pub fn as_slice(&self) -> &[(u64, C, u32)] {
        &self.gens
    }

    pub fn len(&self) -> usize {
        self.gens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.gens.is_empty()
    }

    pub fn into_vec(self) -> Vec<(u64, C, u32)> {
        self.gens
    }
}
