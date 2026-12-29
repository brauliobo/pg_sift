#![forbid(unsafe_code)]

//! Format 1 DML claim/chain-end/lock state machines, group-scan unit navigation
//! & windowing, reader multi-part merge, freeze XID memo, and bulk-load registry
//! (`src/table/f1/{core_pg,tbl_core_pg_ext,gscan_reader_pg,tbl_gscan_reader_pg_ext,seg_load_pg,tbl_seg_load_pg_ext}.c`).

use std::collections::{HashMap, HashSet};

pub const SIFT_TBL_DEL_NONE: i32 = 0;
pub const SIFT_TBL_DEL_SELF: i32 = 1;
pub const SIFT_TBL_DEL_INPROGRESS: i32 = 2;
pub const SIFT_TBL_DEL_DELETED: i32 = 3;
pub const SIFT_TBL_DEL_UPDATED: i32 = 4;

pub const TM_OK: i32 = 0;
pub(crate) const TM_SELF_MODIFIED: i32 = 2;
pub const TM_UPDATED: i32 = 3;
pub const TM_DELETED: i32 = 4;
pub(crate) const TM_BEING_MODIFIED: i32 = 5;
pub(crate) const TM_WOULD_BLOCK: i32 = 6;

pub(crate) const LOCK_WAIT_SKIP: i32 = 1;
pub const LOCK_WAIT_ERROR: i32 = 2;

pub const SIFT_TBL_MAX_OFF: u64 = 291;
pub(crate) const SIFT_SB_PAGES: u64 = 256;
pub const SIFT_SEG_VERS: u32 = 0x0400;
pub const SIFT_COL_FORMAT_VERS: u32 = 4;

// ============================================================================
// 1. Format 1 DML `tomb_claim`, `chain_end`, and `tuple_lock` decisions
// ============================================================================

/// Action returned by `eval_tomb_claim`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TombClaimAction {
    Acquired,
    ReturnTm(i32),
    Updated { succ: u64 },
    LockNotAvailable,
    WaitXid(u32),
    InvariantSelfDeleted,
}

/// Observed tombstone deletion state for a row.
#[derive(Copy, Clone, Debug)]
pub struct TombDelState {
    pub state: i32,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
}

/// Caller options for `eval_tomb_claim`.
#[derive(Copy, Clone, Debug)]
pub struct TombClaimOpts {
    pub lockxid: u32,
    pub cid: u32,
    pub wait: bool,
    pub wait_policy: i32,
    pub locking: bool,
}

/// Evaluates `tomb_claim` state after `sift_tbl_del_state` (`tbl_core_pg_ext.c`).
#[must_use]
pub const fn eval_tomb_claim(del: TombDelState, opts: TombClaimOpts) -> TombClaimAction {
    if del.state == SIFT_TBL_DEL_NONE && opts.lockxid == 0 {
        return TombClaimAction::Acquired;
    }
    if del.state == SIFT_TBL_DEL_SELF {
        if del.cid >= opts.cid || opts.locking {
            return TombClaimAction::ReturnTm(TM_SELF_MODIFIED);
        }
        return TombClaimAction::InvariantSelfDeleted;
    }
    if del.state == SIFT_TBL_DEL_DELETED {
        return TombClaimAction::ReturnTm(TM_DELETED);
    }
    if del.state == SIFT_TBL_DEL_UPDATED {
        return TombClaimAction::Updated { succ: del.succ };
    }
    let wx = if del.state == SIFT_TBL_DEL_INPROGRESS {
        del.xid
    } else {
        opts.lockxid
    };
    if opts.locking && opts.wait_policy == LOCK_WAIT_SKIP {
        return TombClaimAction::ReturnTm(TM_WOULD_BLOCK);
    }
    if opts.locking && opts.wait_policy == LOCK_WAIT_ERROR {
        return TombClaimAction::LockNotAvailable;
    }
    if !opts.wait {
        return TombClaimAction::ReturnTm(TM_BEING_MODIFIED);
    }
    TombClaimAction::WaitXid(wx)
}

/// Step decision for `sift_tbl_f1_chain_end` (`core_pg.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChainEndAction {
    Follow { next_key: u64, xmax: u32, cmax: u32 },
    Done { xmax: u32, cmax: u32 },
}

#[must_use]
pub const fn eval_chain_end_step(
    del_state: i32,
    del_hot: bool,
    del_xid: u32,
    del_cid: u32,
    del_succ: u64,
) -> ChainEndAction {
    if del_state == SIFT_TBL_DEL_UPDATED && del_hot {
        return ChainEndAction::Follow {
            next_key: del_succ,
            xmax: del_xid,
            cmax: del_cid,
        };
    }
    if del_state == SIFT_TBL_DEL_NONE || del_state == SIFT_TBL_DEL_INPROGRESS {
        ChainEndAction::Done { xmax: 0, cmax: 0 }
    } else {
        ChainEndAction::Done {
            xmax: del_xid,
            cmax: del_cid,
        }
    }
}

// ============================================================================
// 2. Group-Scan Unit List, Windowing & Multi-Part Reader Merge
// ============================================================================

/// Pure unit-window calculation (`win_move` in `gscan_reader_pg.c`).
#[must_use]
pub const fn gscan_win_bounds(pos: u32, win_rows: u32, unit_nrows: u32) -> (u32, u32) {
    let wr = if win_rows == 0 { 1 } else { win_rows };
    let lo = (pos / wr) * wr;
    let rem = unit_nrows.saturating_sub(lo);
    let n = if wr < rem { wr } else { rem };
    (lo, n)
}

/// Picks the part with minimum superblock among `have` parts (`tbl_next` in `gscan_reader_pg.c`).
#[must_use]
pub fn reader_pick_min_sb_part(have: &[bool], sbs: &[u32]) -> Option<usize> {
    let mut best: Option<(usize, u32)> = None;
    for (k, (&h, &sb)) in have.iter().zip(sbs.iter()).enumerate() {
        if h && best.is_none_or(|(_, bsb)| sb < bsb) {
            best = Some((k, sb));
        }
    }
    best.map(|(k, _)| k)
}

/// Builds `GroupSrc.leaf[0..=natts]` and `exc` from schema column descriptors (`src_map`).
#[must_use]
pub fn build_gscan_src_map(natts: usize, attnos: &[i32], has_path: &[bool]) -> (Vec<i32>, i32) {
    let mut leaf = vec![-1i32; natts + 1];
    let mut exc = -1i32;
    for (i, (&attno, &hp)) in attnos.iter().zip(has_path.iter()).enumerate() {
        if attno == 0 {
            exc = i as i32;
        } else if attno > 0 && (attno as usize) <= natts && !hp {
            leaf[attno as usize] = i as i32;
        }
    }
    (leaf, exc)
}

// ============================================================================
// 3. Freeze XID Memo, Freeze Swap & Bulk Load Registry (`seg_load_pg.c`)
// ============================================================================

/// Memoized `xid_final` state (`XidFinal` in `seg_load_pg.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct F1XidFinalMemo {
    pub oldest: u32,
    pub xid: u32,
    pub is_final: bool,
}

impl F1XidFinalMemo {
    pub fn eval(
        &mut self,
        xid: u32,
        precedes: impl FnOnce(u32, u32) -> bool,
        did_commit: impl FnOnce(u32) -> bool,
    ) -> bool {
        if self.xid != xid || self.xid == 0 {
            self.xid = xid;
            self.is_final = precedes(xid, self.oldest) && did_commit(xid);
        }
        self.is_final
    }
}

/// Applies `freeze_groups_swap` flags/reserved updates to a directory's segment arrays.
pub fn apply_freeze_groups(
    frozen_gens: &[u64],
    seg_gens: &[u64],
    seg_formats: &[u32],
    seg_flags: &mut [u32],
    seg_reserved: &mut [u32],
) {
    let set: HashSet<u64> = frozen_gens.iter().copied().collect();
    for i in 0..seg_gens.len() {
        if set.contains(&seg_gens[i]) {
            if seg_formats[i] < SIFT_COL_FORMAT_VERS {
                seg_reserved[i] = 0;
            }
            seg_flags[i] &= !SIFT_SEG_VERS;
        }
    }
}

/// Backend-local registry of active Format 1 bulk loads (`loads` list in `seg_load_pg.c`).
#[derive(Clone, Debug, Default)]
pub struct F1LoadRegistry {
    entries: HashMap<u32, (usize, u32)>, // relid -> (load_ptr, subid)
}

impl F1LoadRegistry {
    #[must_use]
    pub fn find(&self, relid: u32) -> Option<usize> {
        self.entries.get(&relid).map(|&(p, _)| p)
    }

    pub fn insert(&mut self, relid: u32, load_ptr: usize, subid: u32) {
        self.entries.insert(relid, (load_ptr, subid));
    }

    pub fn remove(&mut self, relid: u32) {
        self.entries.remove(&relid);
    }

    #[must_use]
    pub fn snapshot_all(&self) -> Vec<usize> {
        self.entries.values().map(|&(p, _)| p).collect()
    }

    #[must_use]
    pub fn snapshot_subxact(&self, subid: u32) -> Vec<usize> {
        self.entries
            .values()
            .filter_map(|&(p, s)| (s == subid).then_some(p))
            .collect()
    }
}

/// Computes dense TID `(vblock, off)` for bulk load row `row_idx` inside unit `unit_idx`
/// starting at `first_vblock`.
#[must_use]
pub const fn load_row_tid(first_vblock: u64, unit_idx: u32, row_idx: u32) -> (u32, u16) {
    let vb = first_vblock + (unit_idx as u64) * SIFT_SB_PAGES + (row_idx as u64) / SIFT_TBL_MAX_OFF;
    let off = ((row_idx as u64) % SIFT_TBL_MAX_OFF) as u16 + 1;
    (vb as u32, off)
}
