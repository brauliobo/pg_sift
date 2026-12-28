use super::*;
use sift_f2_fsm::quarantine::{
    EvalStructHeadBlockArgs, FsmHorizons, QuarantinePeek, eval_shrink_block,
    eval_struct_head_block, eval_tail_blocker, quarantine_lag as fsm_quarantine_lag,
    reclaim_blocker as fsm_reclaim_blocker,
};
use sift_f2_fsm::wire::SiftShrinkBlock;
#[inline]
pub(super) fn has_minimum(tree: &CFsmQueueTree, minimum: u64) -> bool {
    tree.summary.quarantine_min_count != 0 && tree.summary.quarantine_min_safexid == minimum
}
pub unsafe fn sift_rs_fsm_queue_select(
    rel: *mut sift_abi::HostRel,
    head: u32,
    minimum: u64,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(PV_QUEUE_SELECT);
        let mut forest = CFsmQueueForest {
            trees: [CFsmQueueTree::default(); 32],
            n: 0,
        };
        queue_load_inner(rel, head, &mut forest)?;
        if forest.trees[0].dir.rank == u32::MAX {
            *out_ok = false;
            return Ok(());
        }
        let mut first = forest.trees[(forest.n - 1) as usize];
        let mut i = forest.n;
        while i > 0 {
            i -= 1;
            let mut tree = forest.trees[i as usize];
            if !has_minimum(&tree, minimum) {
                continue;
            }
            let (mut path, mut bit) = (0u32, 1u32);
            first.dir.repair_tree = tree.blk;
            while tree.dir.min_safexid != minimum || tree.local_count == 0 {
                if tree.dir.rank == 0 || tree.dir.rank >= 32 || bit == (1u32 << 31) {
                    return Err(corrupt_err(format!(
                        "Invalid quarantine minimum at block {}.",
                        tree.blk
                    )));
                }
                let left = read_tree(rel, tree.next)?;
                if has_minimum(&left, minimum) {
                    tree = left;
                } else {
                    path |= bit;
                    tree = read_tree(rel, tree.dir.right)?;
                }
                bit <<= 1;
            }
            if tree.blk != head {
                first.dir.repair_path = if bit == 1 { 0 } else { path | bit };
                write_tree(rel, head, &first.dir, tree.blk)?;
                if first.dir.repair_path != 0 {
                    repair_path(rel, first)?;
                }
            }
            *out_ok = true;
            return Ok(());
        }
        Err(corrupt_err(
            "The quarantine directory disagrees with its root.",
        ))
    }
}
pub(super) unsafe fn queue_summary(
    rel: *mut sift_abi::HostRel,
    head: u32,
    valid_only: bool,
) -> Result<SiftFsmRootV2, SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(PV_QUEUE_SUMMARY);
        let mut summary = SiftFsmRootV2 {
            quarantine_min_safexid: 0,
            quarantine_min_count: 0,
            window_prev: [0; 3],
        };
        let nblocks = rel_nblocks(rel)?;
        let bound = u64::from(nblocks).max(16) + 1;
        let (mut steps, mut blk) = (0u64, head);
        let mut img = [0u8; BLCKSZ];
        while blk != INVALID_BLOCK_NUMBER {
            steps += 1;
            if steps > bound {
                return Err(corrupt_err(
                    "A chain of the allocator quarantine loops or runs past the file.",
                ));
            }
            read_list_page_copy(rel, blk, SIFT_FSM_CLASS_QUEUE, &mut img)?;
            let p = img.as_ptr().add(SIFT_PAGE_DATA_OFFSET);
            let h = read_hdr(p);
            if !valid_only && (h.flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
                let tree = queue_tree(blk, p);
                merge_min(&mut summary, &tree);
                blk = tree.dir.after;
            } else {
                note_page(&mut summary, p, valid_only);
                blk = h.next_blk;
            }
        }
        Ok(summary)
    }
}
pub unsafe fn sift_rs_fsm_quarantine_refresh(
    rel: *mut sift_abi::HostRel,
    root: *mut u8,
    queue: *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2_pg_phase_visit(PV_QUARANTINE_REFRESH);
        let h = read_hdr(queue);
        let mut dir = SiftQueueDirectory {
            min_safexid: 0,
            children_min: 0,
            children_count: 0,
            rank: 0,
            right: 0,
            after: 0,
            repair_tree: 0,
            repair_path: 0,
        };
        ptr::copy_nonoverlapping(
            fsmq_ptr(queue, h.nentries).cast::<u8>(),
            (&raw mut dir).cast::<u8>(),
            size_of::<SiftQueueDirectory>(),
        );
        let mut summary = queue_summary(rel, dir.after, false)?;
        note_min(&mut summary, dir.children_min, dir.children_count);
        note_page(&mut summary, queue, false);
        let v2_ptr: *mut SiftFsmRootV2 = root
            .add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_ROOT_V2_OFF)
            .cast();
        (*v2_ptr).quarantine_min_safexid = summary.quarantine_min_safexid;
        (*v2_ptr).quarantine_min_count = summary.quarantine_min_count;
        Ok(())
    }
}
pub(crate) fn quarantine_lag_inner(
    rel: *mut sift_abi::HostRel,
    held: u64,
    standby_lag: u64,
) -> Result<u64, SiftError> {
    let nblocks = rel_nblocks(rel)?;
    Ok(fsm_quarantine_lag(nblocks, held, standby_lag))
}
pub fn sift_rs_fsm_quarantine_lag(
    rel: *mut sift_abi::HostRel,
    held: u64,
    standby_lag: u64,
    out_lag: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let lag = quarantine_lag_inner(rel, held, standby_lag)?;
    *out_lag = lag;
    Ok(())
}
pub(crate) unsafe fn quarantine_peek_inner(
    rel: *mut sift_abi::HostRel,
) -> Result<CSiftFsmQuarantinePeek, SiftError> {
    unsafe {
        let rp = peek_root(rel)?;
        let mut p = CSiftFsmQuarantinePeek {
            blocks: rp.qblocks,
            min_safexid: rp.min_xid,
            struct_pending_blocks: rp.struct_blocks,
            ..CSiftFsmQuarantinePeek::default()
        };
        if p.blocks > 0 && p.min_safexid == INVALID_FULL_XID {
            p.min_safexid = queue_summary(rel, rp.qhead, true)?.quarantine_min_safexid;
        }
        if p.struct_pending_blocks > 0 && rp.struct_head != INVALID_BLOCK_NUMBER {
            let sh = peek_struct_head(rel, rp.struct_head)?;
            let (reader_blocked, replay_blocked) =
                eval_struct_head_block(EvalStructHeadBlockArgs {
                    floor: sh.floor,
                    first_epoch: sh.first_epoch,
                    page_lsn: sh.page_lsn,
                    pflags: sh.pflags,
                    needs_wal_live: sh.needs_wal_live,
                    replayed: sh.replayed,
                    root_lsn: rp.root_lsn,
                    has_fence: rp.has_fence,
                    fence_epoch: rp.fence_epoch,
                    fence_lsn: rp.fence_lsn,
                });
            p.struct_reader_blocked = reader_blocked;
            p.struct_replay_blocked = replay_blocked;
        }
        if p.blocks == 0 {
            return Ok(p);
        }
        sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_f2_pg_horizon_try(rel, &mut p.horizon, &mut p.vacuum_reading, output, eb)
        })?;
        p.feedback_horizon = sift_f2_pg_feedback_horizon();
        p.standby_horizon = if sift_f2_pg_standby_streams() {
            let mut sh = 0u64;
            (sift_f2_pg_standby_safe_horizon_try(rel, &mut sh))?;
            sh
        } else {
            0
        };
        Ok(p)
    }
}
pub unsafe fn sift_rs_fsm_quarantine_peek(
    rel: *mut sift_abi::HostRel,
    out: &mut CSiftFsmQuarantinePeek,
) -> Result<(), SiftError> {
    let p = unsafe { quarantine_peek_inner(rel)? };
    *out = p;
    Ok(())
}
fn to_fsm_peek(p: &CSiftFsmQuarantinePeek) -> QuarantinePeek {
    QuarantinePeek {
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
pub(super) fn reclaim_blocker_inner(
    rel: *mut sift_abi::HostRel,
    p: &CSiftFsmQuarantinePeek,
) -> Result<&'static core::ffi::CStr, SiftError> {
    let nblocks = rel_nblocks(rel)?;
    let name = fsm_reclaim_blocker(nblocks, &to_fsm_peek(p));
    Ok(match name {
        "structural_reader" => c"structural_reader",
        "feedback_xmin" => c"feedback_xmin",
        "snapshot" => c"snapshot",
        "safety_window" => c"safety_window",
        "replay_floor" => c"replay_floor",
        _ => c"none",
    })
}
pub fn sift_rs_fsm_reclaim_blocker(
    rel: *mut sift_abi::HostRel,
    p: &CSiftFsmQuarantinePeek,
    out_str: &mut *const c_char,
) -> Result<(), SiftError> {
    let s = reclaim_blocker_inner(rel, p)?;
    *out_str = s.as_ptr();
    Ok(())
}
pub(super) unsafe fn tail_blocker_inner(rel: *mut sift_abi::HostRel) -> Result<c_int, SiftError> {
    unsafe {
        let nblocks = rel_nblocks(rel)?;
        let mut eb = SiftErrBuf::default();
        if nblocks <= 2 {
            return Ok(SHRINK_STILL_OPEN);
        }
        let hw = read_meta_hw(rel)?;
        let (hrel, mut eff_hw) = (rel, hw);
        if hw > nblocks {
            let st3 = sift_rs_fsm_effective_high_water(hrel, hw, nblocks, &mut eff_hw, &mut eb);
            sift_pg_base::pg::error::check_status(st3, &eb)?;
        }
        let mut stats = CSiftFsmStats::default();
        sift_rs_fsm_stats_fast(hrel, &mut stats)?;
        let reusable: u64 = stats.class_blocks.iter().sum();
        if reusable == 0 || !tail_enough(reusable, eff_hw, false) {
            return Ok(SHRINK_STILL_OPEN);
        }
        let (mut end_slab, mut tail) = (false, 0u64);
        sift_rs_fsm_tail_blocks_and_slab(hrel, hw, nblocks, &mut end_slab, &mut tail)?;
        Ok(c_int::from(
            eval_tail_blocker(nblocks, eff_hw, reusable, tail, end_slab) as u16,
        ))
    }
}
pub unsafe fn sift_rs_fsm_tail_blocker(
    rel: *mut sift_abi::HostRel,
    out_blk: &mut c_int,
) -> Result<(), SiftError> {
    let b = unsafe { tail_blocker_inner(rel)? };
    *out_blk = b;
    Ok(())
}
pub unsafe fn sift_rs_fsm_shrink_block(
    rel: *mut sift_abi::HostRel,
    shrink_blocked: u16,
    out_blk: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let p = quarantine_peek_inner(rel)?;
        let nblocks = rel_nblocks(rel)?;
        let standby_blocks = sift_f2_pg_standby_blocks_tail();
        let recorded = match shrink_blocked {
            1 => SiftShrinkBlock::Standby,
            2 => SiftShrinkBlock::Lock,
            3 => SiftShrinkBlock::Snapshot,
            4 => SiftShrinkBlock::TailPinned,
            5 => SiftShrinkBlock::MetaSlabPinned,
            6 => SiftShrinkBlock::BelowThreshold,
            _ => SiftShrinkBlock::Open,
        };
        let horizons = FsmHorizons {
            standby_streams: standby_blocks,
            standby_conflicts: standby_blocks,
            ..FsmHorizons::default()
        };
        let mut res = eval_shrink_block(
            nblocks,
            &to_fsm_peek(&p),
            &horizons,
            recorded,
            SiftShrinkBlock::Open,
        ) as i32;
        if res == SHRINK_STILL_OPEN {
            res = tail_blocker_inner(rel)?;
        }
        *out_blk = res;
        Ok(())
    }
}
