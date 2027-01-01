use super::{
    CSiftFsmQuarantinePeek, Forest, PV_QUARANTINE_REFRESH, PV_QUEUE_SELECT, PV_QUEUE_SUMMARY, SHRINK_STILL_OPEN, Tree,
    note_min, note_page, repair_path, write_tree,
};
use crate::f2::manifest::edit::Lock;
use crate::f2::manifest::fsm::check::{sift_rs_fsm_effective_high_water, stats_fast, tail_blocks_and_slab};
use crate::f2::manifest::fsm::rt::read_list_page;
use crate::f2::manifest::fsm::tree::{peek_root, peek_struct_head, read_meta_hw};
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::{
    rel_nblocks, sift_f2_pg_horizon, sift_f2_pg_phase_visit, sift_f2_pg_standby_safe_horizon,
};
use crate::f2::manifest::{INVALID_BLOCK_NUMBER, corrupt_err};
use crate::manifest::core_f2_wrap::sift_f2_pg_feedback_horizon;
use core::ffi::{CStr, c_int};
use sift_abi::HostRel;
use sift_f2_fsm::quarantine::{
    FsmHorizons, QuarantinePeek, eval_shrink_block, eval_struct_head_block, eval_tail_blocker, tail_enough,
};
use sift_f2_fsm::wire::{INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SiftFsmRootV2, SiftShrinkBlock};
use sift_host::SiftError;

/// Brings the oldest release to the head of the queue. Returns false for a queue without directories.
pub fn queue_select(rel: &HostRel, head: u32, minimum: u64) -> Result<bool, SiftError> {
    sift_f2_pg_phase_visit(PV_QUEUE_SELECT);
    let forest = Forest::load(rel, head)?.0;
    let disagrees = || corrupt_err("The quarantine directory disagrees with its root.");
    let (Some(oldest), Some(&(mut first))) = (forest.first(), forest.last()) else {
        return Err(disagrees());
    };
    if oldest.is_plain() {
        return Ok(false);
    }
    let mut tree = *forest.iter().rev().find(|tree| tree.has_minimum(minimum)).ok_or_else(disagrees)?;
    let (mut path, mut bit) = (0u32, 1u32);
    first.dir.repair_tree = tree.blk;
    while tree.dir.min_safexid != minimum || tree.local_count == 0 {
        if !tree.is_inner() || bit == 1 << 31 {
            return Err(corrupt_err(format!("Invalid quarantine minimum at block {}.", tree.blk)));
        }
        let left = Tree::read(rel, tree.next)?;
        if left.has_minimum(minimum) {
            tree = left;
        } else {
            path |= bit;
            tree = Tree::read(rel, tree.dir.right)?;
        }
        bit <<= 1;
    }
    if tree.blk != head {
        first.dir.repair_path = if bit == 1 { 0 } else { path | bit };
        write_tree(rel, head, &first.dir, Some(tree.blk))?;
        if first.dir.repair_path != 0 {
            repair_path(rel, first)?;
        }
    }
    Ok(true)
}

fn queue_summary(rel: &HostRel, head: u32, valid_only: bool) -> Result<SiftFsmRootV2, SiftError> {
    sift_f2_pg_phase_visit(PV_QUEUE_SUMMARY);
    let mut summary = SiftFsmRootV2::default();
    let mut left = u64::from(rel_nblocks(rel)?).max(16) + 1;
    let mut blk = head;
    while blk != INVALID_BLOCK_NUMBER {
        if left == 0 {
            return Err(corrupt_err("A chain of the allocator quarantine loops or runs past the file."));
        }
        left -= 1;
        let buf = read_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE, Lock::Share)?;
        if !valid_only && buf.page().has_directory() {
            let tree = Tree::of(blk, buf.page())?;
            tree.merge_into(&mut summary);
            blk = tree.dir.after;
        } else {
            note_page(&mut summary, buf.page(), valid_only)?;
            blk = buf.page().list().next_blk;
        }
    }
    Ok(summary)
}

/// Finds the oldest release again, after the head of the queue lost entries.
pub fn quarantine_refresh(rel: &HostRel, root: &mut Page, queue: &Page) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(PV_QUARANTINE_REFRESH);
    let dir = queue.directory()?;
    let mut summary = queue_summary(rel, dir.after, false)?;
    note_min(&mut summary, dir.children_min, dir.children_count);
    note_page(&mut summary, queue, false)?;
    let v2 = root.v2_mut();
    v2.quarantine_min_safexid = summary.quarantine_min_safexid;
    v2.quarantine_min_count = summary.quarantine_min_count;
    Ok(())
}

pub fn quarantine_lag(rel: &HostRel, held: u64, standby_lag: u64) -> Result<u64, SiftError> {
    Ok(sift_f2_fsm::quarantine::quarantine_lag(rel_nblocks(rel)?, held, standby_lag))
}

/// What keeps the released extents from being used again.
pub fn quarantine_peek(rel: &HostRel) -> Result<CSiftFsmQuarantinePeek, SiftError> {
    let root = peek_root(rel)?;
    let mut p = CSiftFsmQuarantinePeek {
        blocks: root.qblocks,
        min_safexid: root.min_xid,
        struct_pending_blocks: root.struct_blocks,
        ..CSiftFsmQuarantinePeek::default()
    };
    if p.blocks > 0 && p.min_safexid == INVALID_FULL_XID {
        p.min_safexid = queue_summary(rel, root.qhead, true)?.quarantine_min_safexid;
    }
    if p.struct_pending_blocks > 0 && root.struct_head != INVALID_BLOCK_NUMBER {
        let head = peek_struct_head(rel, root.struct_head)?;
        (p.struct_reader_blocked, p.struct_replay_blocked) = eval_struct_head_block(
            head.floor,
            head.first_epoch,
            head.page_lsn,
            head.pflags,
            head.needs_wal_live,
            head.replayed,
            root.root_lsn,
            root.has_fence,
            root.fence_epoch,
            root.fence_lsn,
        );
    }
    if p.blocks == 0 {
        return Ok(p);
    }
    let horizon = sift_f2_pg_horizon(rel)?;
    p.horizon = horizon.oldest;
    p.vacuum_reading = horizon.vacuum_reading;
    p.feedback_horizon = sift_f2_pg_feedback_horizon();
    p.standby_horizon = if (crate::host::bindings().f1.sift_maint_standby_streams)() {
        sift_f2_pg_standby_safe_horizon(rel)?
    } else {
        0
    };
    Ok(p)
}

impl From<&CSiftFsmQuarantinePeek> for QuarantinePeek {
    fn from(p: &CSiftFsmQuarantinePeek) -> Self {
        Self {
            blocks: p.blocks,
            min_safexid: p.min_safexid,
            horizon: p.horizon,
            standby_horizon: p.standby_horizon,
            feedback_horizon: p.feedback_horizon,
            struct_pending_blocks: p.struct_pending_blocks,
            vacuum_reading: p.vacuum_reading,
            struct_reader_blocked: p.struct_reader_blocked,
            struct_replay_blocked: p.struct_replay_blocked,
        }
    }
}

pub fn reclaim_blocker(rel: &HostRel, p: &CSiftFsmQuarantinePeek) -> Result<&'static CStr, SiftError> {
    Ok(match sift_f2_fsm::quarantine::reclaim_blocker(rel_nblocks(rel)?, &p.into()) {
        "structural_reader" => c"structural_reader",
        "feedback_xmin" => c"feedback_xmin",
        "snapshot" => c"snapshot",
        "safety_window" => c"safety_window",
        "replay_floor" => c"replay_floor",
        _ => c"none",
    })
}

pub fn tail_blocker(rel: &HostRel) -> Result<c_int, SiftError> {
    let nblocks = rel_nblocks(rel)?;
    if nblocks <= 2 {
        return Ok(SHRINK_STILL_OPEN);
    }
    let hw = read_meta_hw(rel)?;
    let used = sift_rs_fsm_effective_high_water(rel, hw, nblocks)?;
    let reusable: u64 = stats_fast(rel)?.class_blocks.iter().sum();
    if reusable == 0 || !tail_enough(reusable, used, false) {
        return Ok(SHRINK_STILL_OPEN);
    }
    let (tail, end_slab) = tail_blocks_and_slab(rel, hw, nblocks)?;
    Ok(c_int::from(eval_tail_blocker(nblocks, used, reusable, tail, end_slab) as u16))
}

/// Why the last attempt to shorten the file stopped, from what the metapage noted.
pub fn shrink_block(rel: &HostRel, noted: u16) -> Result<c_int, SiftError> {
    let peek = quarantine_peek(rel)?;
    let nblocks = rel_nblocks(rel)?;
    let standby = (crate::host::bindings().maint.sift_maint_standby_blocks_tail)();
    let noted = match noted {
        1 => SiftShrinkBlock::Standby,
        2 => SiftShrinkBlock::Lock,
        3 => SiftShrinkBlock::Snapshot,
        4 => SiftShrinkBlock::TailPinned,
        5 => SiftShrinkBlock::MetaSlabPinned,
        6 => SiftShrinkBlock::BelowThreshold,
        _ => SiftShrinkBlock::Open,
    };
    let horizons = FsmHorizons { standby_streams: standby, standby_conflicts: standby, ..FsmHorizons::default() };
    let block = eval_shrink_block(nblocks, &(&peek).into(), &horizons, noted, SiftShrinkBlock::Open) as i32;
    if block == SHRINK_STILL_OPEN { tail_blocker(rel) } else { Ok(block) }
}
