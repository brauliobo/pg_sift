//! Safe Rust stateful helpers for `src/col/f2/col_delta/srv.c` and `validate.c`:
//! - [`CdTxnStageCache`]: per-transaction staged byte-count cache and `new_tid -> anchor_tid` map
//! - [`find_unique_point_row`]: unique integer match scan for point-delta lookup
//! - [`tid_bit_pos`], [`move_slot_hash`], [`remap_page_loc`]: validation bitmap & sparse paging math.

use std::collections::HashMap;

use sift_shred::{sift_fib64, sift_fmix64};

/// Per-partition staged byte count state.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CdPartStageInfo {
    pub staged_bytes: u64,
    pub staged_valid: bool,
}

/// Per-transaction cache replacing `struct SiftCdRemapCache` in `src/col/f2/col_delta/srv.c`.
#[derive(Debug, Default)]
pub struct CdTxnStageCache {
    parts: HashMap<u64, CdPartStageInfo>,
    staged_moves: HashMap<u64, u64>,
    staged_built: bool,
    pub pinned_checked: bool,
    pub pinned: bool,
}

impl CdTxnStageCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Gets or creates the entry for `part_id`.
    #[inline]
    pub fn part_entry_mut(&mut self, part_id: u64) -> &mut CdPartStageInfo {
        self.parts.entry(part_id).or_default()
    }

    /// Marks all cached per-partition staged byte counts invalid and drops the staged move map.
    pub fn invalidate_staged(&mut self) {
        for v in self.parts.values_mut() {
            v.staged_valid = false;
        }
        self.staged_moves.clear();
        self.staged_built = false;
    }

    /// Returns `true` if `staged_moves` has been populated for the current stage state.
    #[inline]
    pub const fn is_staged_built(&self) -> bool {
        self.staged_built
    }

    /// Marks `staged_moves` as populated.
    #[inline]
    pub fn mark_staged_built(&mut self) {
        self.staged_built = true;
    }

    /// Records `new_tid -> anchor_tid`.
    #[inline]
    pub fn insert_staged_move(&mut self, new_tid: u64, anchor_tid: u64) {
        self.staged_moves.insert(new_tid, anchor_tid);
    }

    /// Looks up `anchor_tid` for `tid` in `staged_moves`.
    #[inline]
    pub fn find_staged_move(&self, tid: u64) -> Option<u64> {
        self.staged_moves.get(&tid).copied()
    }
}

/// Scans `values`/`nulls` for a unique non-null match of `target`.
/// Returns the matching row index, or `-1` if zero or multiple rows match (`srv.c:point_row`).
pub fn find_unique_point_row(values: &[i64], nulls: &[bool], target: i64) -> i32 {
    let mut row = -1i32;
    for (i, (&v, &is_null)) in values.iter().zip(nulls.iter()).enumerate() {
        if !is_null && v == target {
            if row >= 0 {
                return -1;
            }
            row = i as i32;
        }
    }
    row
}

/// Computes `(byte_offset, bit_mask)` for `tid` in the validation TID bitmap (`validate.c:tid_bit`).
#[inline]
pub const fn tid_bit_pos(tid: u64, max_heap_tuples_per_page: u64) -> (u64, u8) {
    let off = (tid as u16) as u64;
    let bit = (tid >> 16)
        .wrapping_mul(max_heap_tuples_per_page)
        .wrapping_add(off.wrapping_sub(1));
    (bit / 8, 1u8 << (bit % 8))
}

/// Computes initial open-addressing probe index for `(part_gen, row)` in `PartMoves` (`validate.c:slot_pos`).
#[inline]
pub const fn move_slot_hash(part_gen: u64, row: u64, mask: u64) -> u64 {
    sift_fmix64(part_gen ^ sift_fib64(row)) & mask
}

/// Resolved location in a `RemapPages` sparse address space (`validate.c:remap_pages_at`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RemapPageLoc {
    /// Inside the resident prefix at byte offset `pos`.
    Resident(usize),
    /// Inside the spilled temp file at page-aligned `file_offset` + `in_page_offset`.
    Spill {
        file_offset: u64,
        in_page_offset: usize,
    },
}

/// Maps logical byte position `pos` to resident prefix or spilled page offset.
#[inline]
pub const fn remap_page_loc(pos: u64, resident_bytes: usize, blcksz: u64) -> RemapPageLoc {
    if pos < resident_bytes as u64 {
        RemapPageLoc::Resident(pos as usize)
    } else {
        let spill_pos = pos - (resident_bytes as u64);
        let in_page = (spill_pos % blcksz) as usize;
        RemapPageLoc::Spill {
            file_offset: spill_pos - (in_page as u64),
            in_page_offset: in_page,
        }
    }
}
