//! Delete routing, L0 href-slab delete intersection, grace-period flush policy,
//! and unified MVCC deletion visibility (`src/col/f2/del/{route.c,delete.h,slab.{h,c}}`).

use crate::delvec::DvGran;
use crate::l0_wire::{SIFT_L0_HEAPREF_MAX_PAGES, SIFT_L0_SLAB_FLUSH_ROWS};
use crate::pend_del::{PendDelIndex, PendDelRec, SIFT_PEND_DEL_FOLD_PAGES};
use crate::wire::{MvccSnapshot, XidOracle};

/// Threshold at or above which deletes bypass the pending buffer and fold directly
/// into part deletion vectors (`SIFT_BULK_DEL_MIN`).
pub const SIFT_BULK_DEL_MIN: usize = 64;
/// Grace-period page cap for young href slabs (`SIFT_L0_GRACE_PAGES`).
pub const SIFT_L0_GRACE_PAGES: u32 = SIFT_L0_HEAPREF_MAX_PAGES / 2;

/// Routing decision for a batch of deletes against a partition (`sift_del_route`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DelRouteDecision {
    /// Append to the partition's pending-delete chain without reading parts.
    AppendPending,
    /// Append to pending deletes and immediately fold the chain into `DV20`s.
    AppendAndFold,
    /// Bypass pending buffer and resolve directly against parts (folding existing pending chain).
    BulkResolve { fold_existing_pending: bool },
}

/// Decides whether `ndels` deletes for a partition with `existing_pd_pages` pending-delete
/// pages should append, append-and-fold, or bulk-resolve.
#[inline]
pub const fn decide_del_route(ndels: usize, existing_pd_pages: usize) -> DelRouteDecision {
    if ndels >= SIFT_BULK_DEL_MIN {
        return DelRouteDecision::BulkResolve {
            fold_existing_pending: existing_pd_pages > 0,
        };
    }
    if existing_pd_pages >= SIFT_PEND_DEL_FOLD_PAGES {
        DelRouteDecision::AppendAndFold
    } else {
        DelRouteDecision::AppendPending
    }
}

/// Computes which deletes in `recs` hit any sorted heap-reference TID in `sorted_tids`
/// (`sift_del_slab_hits`). Returns `(hit_count, hit_flags)`.
pub fn del_slab_hits(sorted_tids: &[u64], recs: &[PendDelRec]) -> (usize, Vec<bool>) {
    let mut hits = vec![false; recs.len()];
    let mut count = 0usize;
    if sorted_tids.is_empty() {
        return (0, hits);
    }
    let lo = sorted_tids[0];
    let hi = *sorted_tids.last().unwrap_or(&0);
    for (i, &r) in recs.iter().enumerate() {
        if r.is_succ() {
            continue;
        }
        let tid = r.raw_tid();
        if tid < lo || tid > hi {
            continue;
        }
        if sorted_tids.binary_search(&tid).is_ok() {
            hits[i] = true;
            count += 1;
        }
    }
    (count, hits)
}

/// Pure grace-period rule deciding whether an L0 href slab is due for background flush
/// (`sift_l0_grace_due`).
#[inline]
pub const fn l0_grace_due(rows: u32, pages: u32, inserters_settled: bool) -> bool {
    rows >= SIFT_L0_SLAB_FLUSH_ROWS / 2 || pages >= SIFT_L0_GRACE_PAGES || inserters_settled
}

/// Background flush state of a partition's slab (`SiftSlabState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SlabDueState {
    Absent,
    Waiting { wait_xid: u64 },
    Due,
}

/// Evaluates whether a slab with `(rows, pages, max_xid)` is absent, waiting on `horizon`,
/// or due for background flush (`sift_l0_slab_due`).
#[inline]
pub const fn evaluate_slab_due(
    has_slab: bool,
    rows: u32,
    pages: u32,
    max_xid: u64,
    horizon: u64,
) -> SlabDueState {
    if !has_slab {
        return SlabDueState::Absent;
    }
    let settled = max_xid == 0 || max_xid < horizon;
    if l0_grace_due(rows, pages, settled) {
        SlabDueState::Due
    } else {
        SlabDueState::Waiting { wait_xid: max_xid }
    }
}

/// Combined MVCC visibility check for a row `(row_idx, tid)` against an optional `DvGran`
/// and optional `PendDelIndex` (which already contains snapshot-visible pending deletes).
#[inline]
pub fn is_row_visible_dead<O: XidOracle + ?Sized>(
    row_idx: u16,
    tid: u64,
    dv_gran: Option<&DvGran>,
    pdel: Option<&PendDelIndex>,
    snap: &MvccSnapshot,
    oracle: &O,
) -> bool {
    if dv_gran.is_some_and(|g| g.is_row_deleted(row_idx, Some(snap), oracle)) {
        return true;
    }
    pdel.is_some_and(|px| px.contains(tid))
}

/// Returns `true` if any unresolved delete TID in `tids[..n]` may lie within `[tid_min, tid_max]`
/// of a part (or if `tid_max == 0`, meaning TID bounds are absent).
pub fn part_may_hold_dels(tids: &[u64], done: &[bool], tid_min: u64, tid_max: u64) -> bool {
    if tid_max == 0 {
        return true;
    }
    for (&tid, &is_done) in tids.iter().zip(done.iter()) {
        if !is_done && tid >= tid_min && tid <= tid_max {
            return true;
        }
    }
    false
}

/// Counts unresolved entries (`!done[i]`).
#[inline]
pub fn count_unresolved(done: &[bool]) -> usize {
    done.iter().filter(|&&d| !d).count()
}

/// Determines whether a lock-free bulk delete view raced with concurrent partition changes.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn lf_view_raced(
    now_manifest_blk: u32,
    v_manifest_blk: u32,
    now_manifest_gen: u64,
    v_manifest_gen: u64,
    now_tail_blk: u32,
    v_tail_blk: u32,
    now_l0_head: u32,
    invalid_blk: u32,
    check_pd: bool,
    now_pd_head: u32,
    v_pd_head: u32,
    now_flags: u32,
    v_flags: u32,
    is_index: bool,
    now_tail_seq: u64,
    v_tail_seq: u64,
    now_cd_appends: u64,
    v_cd_appends: u64,
) -> bool {
    now_manifest_blk != v_manifest_blk
        || now_manifest_gen != v_manifest_gen
        || now_tail_blk != v_tail_blk
        || now_l0_head != invalid_blk
        || (check_pd && now_pd_head != v_pd_head)
        || now_flags != v_flags
        || (is_index && (now_tail_seq != v_tail_seq || now_cd_appends != v_cd_appends))
}

/// Computes the new `section_flags` for a part after applying an in-place DV delta append,
/// returning `Some(new_flags)` if the part descriptor in the manifest needs an update.
#[inline]
pub const fn dv_delta_updated_section_flags(
    cur_flags: u32,
    sflags: u32,
    dv_meta_flag: u32,
) -> Option<u32> {
    if (cur_flags & sflags) != sflags || (cur_flags & dv_meta_flag) != 0 {
        Some((cur_flags & !dv_meta_flag) | sflags)
    } else {
        None
    }
}
