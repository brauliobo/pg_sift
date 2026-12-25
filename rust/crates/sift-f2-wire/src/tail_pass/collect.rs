//! Holder-span summary, holder admission budget, and rehome manifest action
//! classification (`src/col/f2/tail_collect.c`).

use crate::page::BLCKSZ;
use crate::tail_plan::{Extent, Span};

pub const TAIL_MOVE_BLOCKS: u64 = (64u64 << 20) / (BLCKSZ as u64);

/// End of `[start, start + nblocks)` as held in the file: blocks inside the
/// trailing metadata slab (`start >= slab_lo`) pin the entire file up to `high_water`.
#[inline]
pub const fn holder_hi(slab_lo: u32, high_water: u32, start: u32, nblocks: u32) -> u32 {
    if start >= slab_lo {
        high_water
    } else {
        start.saturating_add(nblocks)
    }
}

/// Summarizes `extents` into a `Span` (`tail_add` in `tail_collect.c`).
/// `is_meta[i]` indicates whether `extents[i].start` belongs to the metadata slab
/// (excluded from `span.blocks`).
pub fn summarize_extents(
    kind: u32,
    slab_lo: u32,
    high_water: u32,
    extents: &[Extent],
    is_meta: &[bool],
) -> Span {
    let mut lo = u32::MAX;
    let mut hi = 0u32;
    let mut blocks = 0u64;
    for (i, ext) in extents.iter().enumerate() {
        lo = lo.min(ext.start);
        hi = hi.max(holder_hi(slab_lo, high_water, ext.start, ext.nblocks));
        if !is_meta.get(i).copied().unwrap_or(false) {
            blocks = blocks.saturating_add(u64::from(ext.nblocks));
        }
    }
    Span {
        kind,
        lo,
        hi,
        blocks,
    }
}

/// Computes `meta_hi` for a movable part header and its extent-list pages
/// (`movable_part` in `tail_collect.c`).
pub fn movable_part_meta_hi(
    slab_lo: u32,
    high_water: u32,
    header_blk: u32,
    extlist_pages: &[u32],
) -> u32 {
    let mut meta_hi = holder_hi(slab_lo, high_water, header_blk, 1);
    for &pg in extlist_pages {
        meta_hi = meta_hi.max(holder_hi(slab_lo, high_water, pg, 1));
    }
    meta_hi
}

/// Computes `dv_hi` across deletion-vector extents (`add_part` in `tail_collect.c`).
pub fn dv_extents_hi(slab_lo: u32, high_water: u32, dv_extents: &[Extent]) -> u32 {
    let mut dv_hi = 0u32;
    for ext in dv_extents {
        dv_hi = dv_hi.max(holder_hi(slab_lo, high_water, ext.start, ext.nblocks));
    }
    dv_hi
}

/// Outcome of `admit_holder` (`tail_collect.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HolderAdmit {
    pub admitted: bool,
    pub incomplete: bool,
    pub pad: [u8; 6],
    pub next_blocks: u64,
}

/// Admits one holder consuming `1 + nextlist_pages + extra` pages into a resumed
/// tail window (`admit_holder` in `tail_collect.c`).
pub fn admit_holder_step(
    n_holders: i32,
    limit: i32,
    cur_blocks: u64,
    nextlist_pages: u64,
    extra: u64,
) -> HolderAdmit {
    let pages = 1u64.saturating_add(nextlist_pages).saturating_add(extra);
    if n_holders == limit || cur_blocks.saturating_add(pages) > TAIL_MOVE_BLOCKS {
        HolderAdmit {
            admitted: false,
            incomplete: n_holders == 0,
            pad: [0; 6],
            next_blocks: cur_blocks,
        }
    } else {
        HolderAdmit {
            admitted: true,
            incomplete: false,
            pad: [0; 6],
            next_blocks: cur_blocks.saturating_add(pages),
        }
    }
}

/// Action for one partition list during `sift_tail_rehome_manifest`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RehomeListAction {
    Skip = 0,
    Relist = 1,
    CommitManifest = 2,
    CommitManifestRelist = 3,
}

/// Classifies the manifest rehome action for one partition list.
pub const fn rehome_list_action(
    highest: u32,
    tail_blk: u32,
    path_hi: u32,
    lo: u32,
    packed_swap: bool,
) -> RehomeListAction {
    let move_tail = tail_blk != u32::MAX && tail_blk >= lo;
    let relist = highest >= lo || move_tail;
    if !move_tail && packed_swap {
        return RehomeListAction::Skip;
    }
    if !(relist || path_hi >= lo) {
        return RehomeListAction::Skip;
    }
    if relist && !move_tail {
        RehomeListAction::Relist
    } else if relist {
        RehomeListAction::CommitManifestRelist
    } else {
        RehomeListAction::CommitManifest
    }
}
