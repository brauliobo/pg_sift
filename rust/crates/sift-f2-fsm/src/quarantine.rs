//! MVCC quarantine queue, skew-binary directory forest, standby-aware horizon
//! math, `standby_feedback_pinned`, `relocated` exclusive bypass, and blocker
//! diagnostics (`src/core/f2/fsm/{quarantine.c,reclaim.c,reclaim_release.c,shrink.c}`).

use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard};

use crate::pages::{FsmListPage, FsmRootPage};
use crate::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_LAG_MIN_BLOCKS, SIFT_FSM_LAG_PRESSURE_DIV,
    SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_PIN_BACKPRESSURE_PCT, SIFT_FSM_PIN_MIN_BLOCKS,
    SIFT_FSM_QUEUE_CAP, SIFT_TAIL_SHRINK_FREE_PCT, SIFT_TAIL_SHRINK_MIN_BLOCKS, SiftFsmRootV2,
    SiftQueueDirectory, SiftShrinkBlock,
};

#[inline]
pub const fn xid_is_valid(xid: u64) -> bool {
    xid != INVALID_FULL_XID
}

#[inline]
pub const fn xid_precedes(a: u64, b: u64) -> bool {
    a < b
}

#[inline]
pub const fn xid_follows(a: u64, b: u64) -> bool {
    a > b
}

/// Snapshot of MVCC, standby, and structural-epoch horizons supplied to the FSM.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FsmHorizons {
    /// Primary OldestXmin horizon (`sift_horizon`).
    pub horizon_xid: u64,
    /// Standby-safe lag horizon (`sift_standby_safe_horizon`), `0` if none streams.
    pub standby_lag_xid: u64,
    /// Physical standby `hot_standby_feedback` xmin (`sift_standby_feedback_horizon`), `0` if none.
    pub feedback_xid: u64,
    /// Next transaction ID to be assigned (`ReadNextFullTransactionId`).
    pub next_xid: u64,
    /// True if a physical standby is actively streaming.
    pub standby_streams: bool,
    /// True if `sift.standby_conflicts` is enabled (defers AccessExclusive tail cuts while standby streams).
    pub standby_conflicts: bool,
    /// True if a lock-free VACUUM reader currently reads this relation.
    pub vacuum_reading: bool,
    /// Minimum WAL LSN replayed by all connected standbys (`u64::MAX` if no standby / unlogged).
    pub standby_replay_lsn: u64,
    /// Oldest active structural reader epoch (`u64::MAX` when no structural readers exist; `0` if unattached).
    pub struct_epoch_floor: u64,
    /// Format 2.4+ extended write ceiling (`sift.format_write_ceiling`, `sift.format_24_compat`).
    pub f24_ext_write_allowed: bool,
    /// Active format write version (`sift_format_version`, e.g. `4` or `5`).
    pub format_version: u16,
}

impl Default for FsmHorizons {
    fn default() -> Self {
        Self {
            horizon_xid: 100,
            standby_lag_xid: INVALID_FULL_XID,
            feedback_xid: INVALID_FULL_XID,
            next_xid: 100,
            standby_streams: false,
            standby_conflicts: true,
            vacuum_reading: false,
            standby_replay_lsn: u64::MAX,
            struct_epoch_floor: u64::MAX,
            f24_ext_write_allowed: true,
            format_version: 5,
        }
    }
}

impl FsmHorizons {
    /// True when `standby_streams && standby_conflicts` (`sift_maint_standby_blocks_tail`).
    #[inline]
    pub const fn standby_blocks_tail(&self) -> bool {
        self.standby_streams && self.standby_conflicts
    }

    /// Tail shrink policy string (`sift_fsm_tail_policy`).
    #[inline]
    pub const fn tail_policy(&self) -> &'static str {
        if !self.standby_streams {
            "allowed"
        } else if self.standby_blocks_tail() {
            "standby_deferred"
        } else {
            "standby_horizon"
        }
    }
}

/// Updates `SiftFsmRootV2`'s `(quarantine_min_safexid, quarantine_min_count)` with `(xid, count)`.
pub fn quarantine_note_count(v2: &mut SiftFsmRootV2, xid: u64, count: u32) {
    if count == 0 {
        return;
    }
    if v2.quarantine_min_count == 0 || xid_precedes(xid, v2.quarantine_min_safexid) {
        v2.quarantine_min_safexid = xid;
        v2.quarantine_min_count = count;
    } else if xid == v2.quarantine_min_safexid {
        v2.quarantine_min_count = v2.quarantine_min_count.saturating_add(count);
    }
}

/// Updates `SiftFsmRootV2`'s minimum summary with a single quarantined extent's `safexid`.
#[inline]
pub fn quarantine_note(v2: &mut SiftFsmRootV2, xid: u64) {
    quarantine_note_count(v2, xid, 1);
}

/// Effective standby lag horizon (`sift_fsm_quarantine_lag`).
///
/// Releases at raw horizon once quarantine pressure exceeds `max(nblocks / 10, 64)`
/// or reaches `>= 30%` of relation size.
pub fn quarantine_lag(nblocks: u32, held: u64, standby_lag: u64) -> u64 {
    let nb = u64::from(nblocks);
    let floor = (nb / SIFT_FSM_LAG_PRESSURE_DIV).max(SIFT_FSM_LAG_MIN_BLOCKS);
    if held > floor || (nb > 0 && held * 100 >= nb * SIFT_FSM_PIN_BACKPRESSURE_PCT) {
        INVALID_FULL_XID
    } else {
        standby_lag
    }
}

/// Evaluates whether a quarantined extent with `safexid` has matured (`xid_matured`).
pub fn xid_matured(
    exclusive: bool,
    standby_horizon: u64,
    horizon: u64,
    lag: u64,
    vacuum_reading: bool,
    safexid: u64,
) -> bool {
    if !xid_is_valid(safexid) {
        return true;
    }
    if exclusive {
        return !xid_is_valid(standby_horizon) || xid_precedes(safexid, standby_horizon);
    }
    if vacuum_reading || (xid_is_valid(lag) && !xid_precedes(safexid, lag)) {
        return false;
    }
    xid_precedes(safexid, horizon)
}

/// Preview horizon used before taking `AccessExclusiveLock` (`preview_horizon` in `shrink.c`).
#[inline]
pub const fn preview_horizon(standby_conflicts: bool, standby: u64, next_xid: u64) -> u64 {
    if !standby_conflicts && standby == next_xid {
        INVALID_FULL_XID
    } else {
        standby
    }
}

/// Exact `rc18` tail-shrink horizon selection (`tail_shrink_pass` in `shrink.c`),
/// preserving the `relocated` exclusive bypass when `standby < next_xid` or no standby!
#[inline]
pub const fn tail_shrink_horizons(
    relocated: bool,
    standby_conflicts: bool,
    standby: u64,
    next_xid: u64,
) -> (u64, u64) {
    let cut_relocated = relocated && (!xid_is_valid(standby) || xid_precedes(standby, next_xid));
    let cut_horizon = if cut_relocated {
        INVALID_FULL_XID
    } else {
        preview_horizon(standby_conflicts, standby, next_xid)
    };
    let lock_horizon = if cut_relocated {
        INVALID_FULL_XID
    } else {
        standby
    };
    (cut_horizon, lock_horizon)
}

/// Exact `rc18` `standby_feedback_pinned` predicate (`shrink.c`).
#[inline]
pub const fn standby_feedback_pinned(horizons: &FsmHorizons, peek: &QuarantinePeek) -> bool {
    if !horizons.standby_conflicts || !horizons.standby_streams {
        return false;
    }
    peek.blocks > 0
        && xid_is_valid(peek.min_safexid)
        && xid_is_valid(peek.feedback_horizon)
        && !xid_precedes(peek.min_safexid, peek.feedback_horizon)
}

/// O(1) quarantine diagnostics snapshot (`SiftFsmQuarantinePeek`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct QuarantinePeek {
    pub blocks: u64,
    pub min_safexid: u64,
    pub horizon: u64,
    pub standby_horizon: u64,
    pub feedback_horizon: u64,
    pub struct_pending_blocks: u64,
    pub vacuum_reading: bool,
    pub struct_reader_blocked: bool,
    pub struct_replay_blocked: bool,
}

/// Classifies the primary reclamation blocker (`sift_fsm_reclaim_blocker`).
pub fn reclaim_blocker(nblocks: u32, p: &QuarantinePeek) -> &'static str {
    let held = p.blocks > 0 && xid_is_valid(p.min_safexid);
    if (p.blocks > 0 && p.vacuum_reading) || p.struct_reader_blocked {
        return "structural_reader";
    }
    if held && !xid_precedes(p.min_safexid, p.horizon) {
        if xid_is_valid(p.feedback_horizon) && !xid_precedes(p.min_safexid, p.feedback_horizon) {
            return "feedback_xmin";
        }
        return "snapshot";
    }
    let lag = quarantine_lag(nblocks, p.blocks, p.standby_horizon);
    if held && xid_is_valid(lag) && !xid_precedes(p.min_safexid, lag) {
        return "safety_window";
    }
    if p.struct_replay_blocked {
        return "replay_floor";
    }
    "none"
}

/// Evaluates whether a free block count meets the tail-shrink threshold (`sift_fsm_tail_enough`).
#[inline]
pub const fn tail_enough(blocks: u64, total: u32, relocated: bool) -> bool {
    if relocated {
        blocks > 0
    } else {
        blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS
            && blocks * 100 >= (total as u64) * SIFT_TAIL_SHRINK_FREE_PCT
    }
}

/// Coarse O(1) free-space summary (`SiftTailCoarse`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TailCoarse {
    pub reusable: u64,
    pub quarantine: u64,
    pub meta_free: u64,
    pub struct_pending: u64,
    pub beyond_hw: u64,
    pub total: u64,
}

impl TailCoarse {
    pub fn from_root(root: &FsmRootPage, hw: u32, nblocks: u32) -> Self {
        let reusable = root.meta.reusable_blocks();
        let quarantine = root.meta.quarantine_blocks;
        let meta_free =
            u64::from(root.meta.meta_free_count) + u64::from(root.meta.pool_mask.count_ones());
        let struct_pending = root.struct_queue.blocks;
        let beyond_hw = u64::from(nblocks.saturating_sub(hw));
        Self {
            reusable,
            quarantine,
            meta_free,
            struct_pending,
            beyond_hw,
            total: reusable + quarantine + meta_free + struct_pending + beyond_hw,
        }
    }

    #[inline]
    pub const fn eligible(&self, hw: u32, relocated: bool) -> bool {
        self.beyond_hw > 0 || tail_enough(self.total, hw, relocated)
    }
}

/// Evaluates MVCC quarantine backpressure (`quarantine_backpressure` in `reclaim_release.c`).
pub fn quarantine_backpressure_eval(
    hw: u32,
    nblocks: u32,
    mvcc_blocks: u64,
    not_live: u64,
    min_blocks: u64,
    extra_blocks: u64,
    horizons: &FsmHorizons,
) -> bool {
    if extra_blocks > 0 && mvcc_blocks == 0 {
        return false;
    }
    let total_mvcc = mvcc_blocks.saturating_add(extra_blocks);
    let min_req = if min_blocks == 0 {
        SIFT_FSM_PIN_MIN_BLOCKS
    } else {
        min_blocks
    };
    if total_mvcc < min_req {
        return false;
    }
    let eff_hw = u64::from(hw.min(nblocks));
    let live = if eff_hw > not_live {
        eff_hw - not_live
    } else {
        1
    };
    if total_mvcc * 100 < live * SIFT_FSM_PIN_BACKPRESSURE_PCT {
        return false;
    }
    xid_precedes(horizons.horizon_xid, horizons.next_xid)
        || horizons.vacuum_reading
        || horizons.standby_streams
}

/// Evaluates `SiftShrinkBlock` from peek + tail blocker (`sift_fsm_shrink_block`).
pub fn eval_shrink_block(
    nblocks: u32,
    peek: &QuarantinePeek,
    horizons: &FsmHorizons,
    last_blocked: SiftShrinkBlock,
    tail_blocker: SiftShrinkBlock,
) -> SiftShrinkBlock {
    let blocker = reclaim_blocker(nblocks, peek);
    if (peek.blocks > 0 && peek.vacuum_reading) || blocker == "structural_reader" {
        return SiftShrinkBlock::Lock;
    }
    if matches!(blocker, "feedback_xmin" | "safety_window" | "replay_floor") {
        return SiftShrinkBlock::Standby;
    }
    if blocker == "snapshot" {
        return SiftShrinkBlock::Snapshot;
    }
    if horizons.standby_blocks_tail() || last_blocked == SiftShrinkBlock::Standby {
        return SiftShrinkBlock::Standby;
    }
    if last_blocked == SiftShrinkBlock::Lock {
        return SiftShrinkBlock::Lock;
    }
    tail_blocker
}

// ---------------------------------------------------------------------------
// Skew-binary quarantine directory forest (`quarantine.c`)
// ---------------------------------------------------------------------------

/// One tree root in the skew-binary quarantine directory (`FsmQueueTree`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct QueueTree {
    pub blk: BlockNo,
    pub dir: SiftQueueDirectory,
    pub summary: SiftFsmRootV2,
    pub next: u32,
    pub local_count: u32,
}

impl QueueTree {
    pub fn from_page(blk: BlockNo, page: &FsmListPage) -> Self {
        let Some(dir) = page.directory else {
            let dir = SiftQueueDirectory {
                rank: u32::MAX,
                ..SiftQueueDirectory::default()
            };
            return Self {
                blk,
                dir,
                summary: SiftFsmRootV2::default(),
                next: page.next_blk,
                local_count: 0,
            };
        };
        let local_count = page.raw_pad >> 16;
        let mut summary = SiftFsmRootV2::default();
        quarantine_note_count(&mut summary, dir.min_safexid, local_count);
        quarantine_note_count(&mut summary, dir.children_min, dir.children_count);
        Self {
            blk,
            dir,
            summary,
            next: page.next_blk,
            local_count,
        }
    }

    #[inline]
    pub fn has_minimum(&self, minimum: u64) -> bool {
        self.summary.quarantine_min_count > 0 && self.summary.quarantine_min_safexid == minimum
    }
}

fn join_children(dir: &mut SiftQueueDirectory, left: &QueueTree, right: &QueueTree) {
    let mut summary = SiftFsmRootV2::default();
    quarantine_note_count(
        &mut summary,
        left.summary.quarantine_min_safexid,
        left.summary.quarantine_min_count,
    );
    quarantine_note_count(
        &mut summary,
        right.summary.quarantine_min_safexid,
        right.summary.quarantine_min_count,
    );
    dir.children_min = summary.quarantine_min_safexid;
    dir.children_count = summary.quarantine_min_count;
    dir.rank = left.dir.rank + 1;
    dir.right = right.blk.as_u32();
    dir.after = right.dir.after;
}

/// Skew-binary forest of up to 32 quarantine tree roots (`FsmQueueForest`).
#[derive(Clone, Debug, Default)]
pub struct QueueForest {
    pub trees: Vec<QueueTree>,
}

impl QueueForest {
    /// Prepends a new quarantine page `blk` into the skew-binary forest (`sift_fsm_queue_push`).
    pub fn push(&mut self, blk: BlockNo, page: &mut FsmListPage) -> Result<(), SiftError> {
        if page.entries.len() > SIFT_FSM_QUEUE_CAP {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "quarantine page exceeds SIFT_FSM_QUEUE_CAP ({} > {SIFT_FSM_QUEUE_CAP})",
                    page.entries.len()
                ),
            });
        }
        let mut dir = SiftQueueDirectory {
            after: page.next_blk,
            right: BlockNo::INVALID.as_u32(),
            ..SiftQueueDirectory::default()
        };
        let n = self.trees.len();
        if n >= 2 && self.trees[n - 1].dir.rank == self.trees[n - 2].dir.rank {
            let left = self.trees[n - 1];
            let right = self.trees[n - 2];
            join_children(&mut dir, &left, &right);
            self.trees.truncate(n - 2);
        }
        if self.trees.len() >= 32 {
            return Err(SiftError::CorruptIndex {
                msg: "skew binary quarantine forest exceeded 32 roots".to_owned(),
                detail: String::new(),
            });
        }
        page.flags |= SIFT_FSM_PAGE_DIRECTORY;
        page.directory = Some(dir);
        page.summarize_queue();
        self.trees.push(QueueTree::from_page(blk, page));
        Ok(())
    }

    /// Loads the forest starting at `head`, repairing any pending `repair_path`
    /// (`sift_fsm_queue_load`).
    pub fn load<H: Host>(host: &H, rel: RelHandle, head: BlockNo) -> Result<Self, SiftError> {
        let mut forest = Self::default();
        if !head.is_valid() {
            return Ok(forest);
        }
        let mut tree = read_queue_tree(host, rel, head)?;
        if tree.dir.repair_path != 0 {
            repair_queue_path(host, rel, tree)?;
            tree = read_queue_tree(host, rel, head)?;
        }
        loop {
            if forest.trees.len() >= 32 {
                return Err(SiftError::CorruptIndex {
                    msg: "Too many quarantine directory roots.".to_owned(),
                    detail: String::new(),
                });
            }
            forest.trees.push(tree);
            if tree.dir.rank == u32::MAX || !BlockNo::new(tree.dir.after).is_valid() {
                break;
            }
            tree = read_queue_tree(host, rel, BlockNo::new(tree.dir.after))?;
        }
        forest.trees.reverse();
        Ok(forest)
    }

    /// Swaps the page containing `minimum` safexid into `head` so batch reclaim can
    /// pop it in O(log P) page reads (`sift_fsm_queue_select`).
    pub fn select_minimum<H: Host>(
        host: &H,
        rel: RelHandle,
        head: BlockNo,
        minimum: u64,
    ) -> Result<bool, SiftError> {
        let forest = Self::load(host, rel, head)?;
        if forest.trees.is_empty() || forest.trees[0].dir.rank == u32::MAX {
            return Ok(false);
        }
        let mut first = forest.trees[forest.trees.len() - 1];
        for &root_tree in forest.trees.iter().rev() {
            if !root_tree.has_minimum(minimum) {
                continue;
            }
            let mut tree = root_tree;
            let mut path = 0u32;
            let mut bit = 1u32;
            first.dir.repair_tree = tree.blk.as_u32();
            while tree.dir.min_safexid != minimum || tree.local_count == 0 {
                if tree.dir.rank == 0 || tree.dir.rank >= 32 || bit == (1u32 << 31) {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("Invalid quarantine minimum at block {}.", tree.blk.as_u32()),
                        detail: String::new(),
                    });
                }
                let left = read_queue_tree(host, rel, BlockNo::new(tree.next))?;
                if left.has_minimum(minimum) {
                    tree = left;
                } else {
                    path |= bit;
                    tree = read_queue_tree(host, rel, BlockNo::new(tree.dir.right))?;
                }
                bit <<= 1;
            }
            if tree.blk != head {
                first.dir.repair_path = if bit == 1 { 0 } else { path | bit };
                write_queue_tree(host, rel, head, &first.dir, Some(tree.blk))?;
                if first.dir.repair_path != 0 {
                    repair_queue_path(host, rel, first)?;
                }
            }
            return Ok(true);
        }
        Err(SiftError::CorruptIndex {
            msg: "The quarantine directory disagrees with its root.".to_owned(),
            detail: format!("minimum safexid={minimum}"),
        })
    }
}

fn read_queue_tree<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
) -> Result<QueueTree, SiftError> {
    let mut buf = [0u8; BLCKSZ];
    host.read_page(rel, blk.as_u32(), &mut buf)?;
    let list = FsmListPage::decode(&buf, SIFT_FSM_CLASS_QUEUE)?;
    Ok(QueueTree::from_page(blk, &list))
}

fn write_queue_tree<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    dir: &SiftQueueDirectory,
    swap_target: Option<BlockNo>,
) -> Result<(), SiftError> {
    let mut tx = XlogGuard::start(host, rel)?;
    let s_head = tx.register_delta(blk)?;
    let mut head_page = FsmListPage::decode(tx.page(s_head), SIFT_FSM_CLASS_QUEUE)?;

    if let Some(target_blk) = swap_target {
        let s_target = tx.register_delta(target_blk)?;
        let mut target_page = FsmListPage::decode(tx.page(s_target), SIFT_FSM_CLASS_QUEUE)?;
        core::mem::swap(&mut head_page.entries, &mut target_page.entries);
        target_page.encode_into(tx.page_mut(s_target), false)?;
    }

    head_page.directory = Some(*dir);
    head_page.flags |= SIFT_FSM_PAGE_DIRECTORY;
    head_page.encode_into(tx.page_mut(s_head), false)?;
    let _proof = tx.commit(&SiftPageValidator)?;
    Ok(())
}

fn repair_queue_path<H: Host>(
    host: &H,
    rel: RelHandle,
    mut head: QueueTree,
) -> Result<(), SiftError> {
    let mut path = head.dir.repair_path;
    let mut blk = BlockNo::new(head.dir.repair_tree);
    let mut parents = Vec::with_capacity(32);

    while path > 1 {
        let tree = read_queue_tree(host, rel, blk)?;
        if tree.dir.rank == 0 || tree.dir.rank >= 32 || parents.len() >= 32 {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Invalid quarantine directory path at block {}.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
        parents.push(tree);
        blk = if (path & 1) != 0 {
            BlockNo::new(tree.dir.right)
        } else {
            BlockNo::new(tree.next)
        };
        path >>= 1;
    }

    while let Some(mut tree) = parents.pop() {
        let left = read_queue_tree(host, rel, BlockNo::new(tree.next))?;
        let right = read_queue_tree(host, rel, BlockNo::new(tree.dir.right))?;
        join_children(&mut tree.dir, &left, &right);
        if tree.blk != head.blk {
            write_queue_tree(host, rel, tree.blk, &tree.dir, None)?;
        } else {
            head.dir = tree.dir;
        }
    }
    head.dir.repair_path = 0;
    head.dir.repair_tree = 0;
    write_queue_tree(host, rel, head.blk, &head.dir, None)?;
    Ok(())
}

/// Evaluates whether the head of the structural queue is blocked by a reader or
/// by standby replay lag (`fsm_quarantine/ops.rs:quarantine_peek_inner`).
/// Returns `(struct_reader_blocked, struct_replay_blocked)`.
#[allow(clippy::too_many_arguments)]
pub const fn eval_struct_head_block(
    floor: u64,
    first_epoch: u64,
    page_lsn: u64,
    pflags: u16,
    needs_wal_live: bool,
    replayed: u64,
    root_lsn: u64,
    has_fence: bool,
    fence_epoch: u64,
    fence_lsn: u64,
) -> (bool, bool) {
    if floor == 0 || (first_epoch > 0 && first_epoch >= floor) {
        return (true, false);
    }
    if first_epoch > 0 && needs_wal_live && replayed != u64::MAX {
        let need = if has_fence && first_epoch <= fence_epoch {
            fence_lsn
        } else if (pflags & crate::wire::SIFT_FSM_PAGE_STRUCT_BATCH) == 0 && root_lsn > replayed {
            page_lsn
        } else {
            root_lsn
        };
        if need > replayed {
            return (false, true);
        }
    }
    (false, false)
}

/// Classifies the tail shrink blocker given reusable/tail block counts and end-slab state
/// (`fsm_quarantine/ops.rs:tail_blocker_inner`).
pub fn eval_tail_blocker(
    nblocks: u32,
    eff_hw: u32,
    reusable: u64,
    tail: u64,
    end_slab: bool,
) -> SiftShrinkBlock {
    if nblocks <= 2 || reusable == 0 || !tail_enough(reusable, eff_hw, false) {
        return SiftShrinkBlock::Open;
    }
    if tail_enough(tail, nblocks, false) {
        return SiftShrinkBlock::Open;
    }
    if end_slab {
        return SiftShrinkBlock::MetaSlabPinned;
    }
    if tail == 0 || reusable > tail {
        return SiftShrinkBlock::TailPinned;
    }
    SiftShrinkBlock::BelowThreshold
}

/// Summarizes minimum `fence` and tie count over a quarantine page's extents
/// (`fsm_core.rs:sift_fsm_queue_summarize`). Returns `(pad, min_xid)`.
pub fn summarize_queue_extents(exts: &[crate::wire::SiftFsmExtent]) -> (u32, u64) {
    let mut slot = 0usize;
    let mut count = 0u32;
    for (i, e) in exts.iter().enumerate() {
        if e.fence < exts[slot].fence {
            slot = i;
            count = 0;
        }
        if e.fence == exts[slot].fence {
            count += 1;
        }
    }
    let pad = (count << 16) | (slot as u32);
    let min_xid = if count != 0 {
        exts[slot].fence
    } else {
        INVALID_FULL_XID
    };
    (pad, min_xid)
}
