use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_host::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET};
use sift_shred::crc32c;

const WATCH_PAGE_DATA_OFF: usize = SIFT_PAGE_DATA_OFFSET as usize;
const WATCH_COL_DELTA_PAGE_HDR_SIZE: usize = 64;
const WATCH_OPAQUE_GEN_OFF: usize = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;

/// Raw-page head snapshot matching C `SiftColDeltaHeadSeen`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchHeadSeenRaw {
    pub generation: u64,
    pub used: u32,
    pub sum: u32,
    pub chain_pages: u16,
    pub prev_blk: u32,
}

/// Extracts `SiftPageGetUsed(page)` from an 8192-byte page slice.
#[inline]
pub fn watch_page_used(page: &[u8]) -> u32 {
    if page.len() < 14 {
        return 0;
    }
    let pd_lower = u16_at(page, 12) as usize;
    pd_lower.saturating_sub(WATCH_PAGE_DATA_OFF) as u32
}

/// Computes a [`WatchHeadSeenRaw`] snapshot for `page[..used]`.
pub fn watch_compute_head_seen(page: &[u8], used: u32) -> Option<WatchHeadSeenRaw> {
    if page.len() < SIFT_RS_BLCKSZ {
        return None;
    }
    let first_off = WATCH_PAGE_DATA_OFF + WATCH_COL_DELTA_PAGE_HDR_SIZE;
    let end_off = (WATCH_PAGE_DATA_OFF + used as usize).min(SIFT_RS_BLCKSZ);
    let rec_slice = if end_off >= first_off {
        &page[first_off..end_off]
    } else {
        &[]
    };
    Some(WatchHeadSeenRaw {
        generation: u64_at(page, WATCH_OPAQUE_GEN_OFF),
        used,
        sum: crc32c(rec_slice),
        chain_pages: u16_at(page, WATCH_PAGE_DATA_OFF + 18),
        prev_blk: u32_at(page, WATCH_PAGE_DATA_OFF + 12),
    })
}

/// Validates that raw 8192-byte page `now` still matches `held` (same generation,
/// depth, predecessor link, monotonic `used`, and identical prefix CRC32C).
pub fn watch_same_page_bytes(held: &WatchHeadSeenRaw, now: &[u8]) -> bool {
    if now.len() < SIFT_RS_BLCKSZ {
        return false;
    }
    let now_used = watch_page_used(now);
    let now_gen = u64_at(now, WATCH_OPAQUE_GEN_OFF);
    let now_prev = u32_at(now, WATCH_PAGE_DATA_OFF + 12);
    let now_chain_pages = u16_at(now, WATCH_PAGE_DATA_OFF + 18);
    if held.generation != now_gen
        || held.chain_pages != now_chain_pages
        || held.prev_blk != now_prev
        || now_used < held.used
    {
        return false;
    }
    let first_off = WATCH_PAGE_DATA_OFF + WATCH_COL_DELTA_PAGE_HDR_SIZE;
    let end_off = WATCH_PAGE_DATA_OFF + held.used as usize;
    let slice = if end_off >= first_off && end_off <= SIFT_RS_BLCKSZ {
        &now[first_off..end_off]
    } else {
        &[]
    };
    crc32c(slice) == held.sum
}

#[derive(Debug)]
pub struct WatchMatchesFieldsArgs {
    pub w_npages: i32,
    pub w_manifest_blk: u32,
    pub w_manifest_gen: u64,
    pub w_tail_blk: u32,
    pub w_delta_head_blkno: u32,
    pub manifest_blk: u32,
    pub manifest_gen: u64,
    pub tail_blk: u32,
    pub delta_head_blkno: u32,
    pub npages: i32,
}
/// Checks whether a watch tuple matches the current manifest/tail/anchor tuple.
#[inline]
pub const fn watch_matches_fields(
    WatchMatchesFieldsArgs {
        w_npages,
        w_manifest_blk,
        w_manifest_gen,
        w_tail_blk,
        w_delta_head_blkno,
        manifest_blk,
        manifest_gen,
        tail_blk,
        delta_head_blkno,
        npages,
    }: WatchMatchesFieldsArgs,
) -> bool {
    w_npages == npages
        && w_manifest_blk == manifest_blk
        && w_manifest_gen == manifest_gen
        && w_tail_blk == tail_blk
        && w_delta_head_blkno == delta_head_blkno
}

/// Decision for visiting a single directory entry during `sift_col_delta_watch_read`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WatchEntryAction {
    /// Entry is the previously watched head page: verify `blkno == watch.blk` and read head.
    ReadHead,
    /// Entry is pruned out before the newest page; caller accumulates `skipped_bloom`.
    Skip { add_skipped_bloom: u64 },
    /// Entry must be read, link-checked against `(depth = i + 1, prev_blk)`, and visited from 0.
    ReadNew {
        expected_depth: i32,
        expected_prev: u32,
    },
    /// Watch mismatch: abort incremental read.
    Mismatch,
}

#[derive(Debug)]
pub struct WatchDecideEntryArgs {
    pub i: i32,
    pub watch_npages: i32,
    pub watch_blk: u32,
    pub anchor_npages: i32,
    pub entry_blkno: u32,
    pub entry_part_gen: u64,
    pub entry_attnum_bloom: u64,
    pub entry_wanted: bool,
    pub prune_present: bool,
    pub prune_part_gen: u64,
    pub prev_blk: u32,
}
/// Computes the exact action for directory entry `i` during an incremental watch walk
/// (`watch_walk_entry` in `pg_bridge.c`).
pub const fn watch_decide_entry(
    WatchDecideEntryArgs {
        i,
        watch_npages,
        watch_blk,
        anchor_npages,
        entry_blkno,
        entry_part_gen,
        entry_attnum_bloom,
        entry_wanted,
        prune_present,
        prune_part_gen,
        prev_blk,
    }: WatchDecideEntryArgs,
) -> WatchEntryAction {
    if i < watch_npages {
        if entry_blkno == watch_blk {
            WatchEntryAction::ReadHead
        } else {
            WatchEntryAction::Mismatch
        }
    } else if i < anchor_npages - 1 && !entry_wanted {
        let add = if prune_present
            && (prune_part_gen == 0 || entry_part_gen == 0 || entry_part_gen == prune_part_gen)
        {
            entry_attnum_bloom
        } else {
            0
        };
        WatchEntryAction::Skip {
            add_skipped_bloom: add,
        }
    } else {
        WatchEntryAction::ReadNew {
            expected_depth: i + 1,
            expected_prev: prev_blk,
        }
    }
}

/// Validates reverse-walk step invariants for `sift_col_delta_walk_reverse`.
pub const fn walk_reverse_check_data_blk(
    indexed: bool,
    prev: u32,
    expected_entry_blk: u32,
) -> bool {
    prev != u32::MAX && (!indexed || prev == expected_entry_blk)
}
