//! Split submodule of `fsm_quarantine`.

use sift_f2_fsm::quarantine::{
    FsmHorizons, QuarantinePeek, eval_shrink_block, eval_struct_head_block, eval_tail_blocker,
    quarantine_lag as fsm_quarantine_lag, reclaim_blocker as fsm_reclaim_blocker,
};
use sift_f2_fsm::wire::SiftShrinkBlock;

use super::*;

#[inline]
pub(super) fn has_minimum(tree: &CFsmQueueTree, minimum: u64) -> bool {
    tree.summary.quarantine_min_count != 0 && tree.summary.quarantine_min_safexid == minimum
}

/// FFI entrypoint for `sift_fsm_queue_select`.
///
/// # Safety
/// `rel` and `out_ok` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_queue_select(
    rel: *mut c_void,
    head: u32,
    minimum: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2_pg_phase_visit(PV_QUEUE_SELECT) };
        let mut forest = CFsmQueueForest {
            trees: [CFsmQueueTree::default(); 32],
            n: 0,
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { queue_load_inner(rel, head, &mut forest)? };
        if forest.trees[0].dir.rank == u32::MAX {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = false };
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
            let mut path = 0u32;
            let mut bit = 1u32;
            first.dir.repair_tree = tree.blk;
            while tree.dir.min_safexid != minimum || tree.local_count == 0 {
                if tree.dir.rank == 0 || tree.dir.rank >= 32 || bit == (1u32 << 31) {
                    return Err(corrupt_err(format!(
                        "Invalid quarantine minimum at block {}.",
                        tree.blk
                    )));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let left = unsafe { read_tree(rel, tree.next)? };
                if has_minimum(&left, minimum) {
                    tree = left;
                } else {
                    path |= bit;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    tree = unsafe { read_tree(rel, tree.dir.right)? };
                }
                bit <<= 1;
            }
            if tree.blk != head {
                first.dir.repair_path = if bit == 1 { 0 } else { path | bit };
                write_tree(rel, head, &first.dir, tree.blk)?;
                if first.dir.repair_path != 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { repair_path(rel, first)? };
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = true };
            return Ok(());
        }
        Err(corrupt_err(
            "The quarantine directory disagrees with its root.",
        ))
    })
}

pub(super) unsafe fn queue_summary(
    rel: *mut c_void,
    head: u32,
    valid_only: bool,
) -> Result<SiftFsmRootV2, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2_pg_phase_visit(PV_QUEUE_SUMMARY) };
    let mut summary = SiftFsmRootV2 {
        quarantine_min_safexid: 0,
        quarantine_min_count: 0,
        window_prev: [0; 3],
    };
    let nblocks = rel_nblocks(rel)?;
    let bound = u64::from(nblocks).max(16) + 1;
    let mut steps = 0u64;
    let mut blk = head;
    let mut img = [0u8; BLCKSZ];
    while blk != INVALID_BLOCK_NUMBER {
        steps += 1;
        if steps > bound {
            return Err(corrupt_err(
                "A chain of the allocator quarantine loops or runs past the file.",
            ));
        }
        read_list_page_copy(rel, blk, SIFT_FSM_CLASS_QUEUE, &mut img)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { img.as_ptr().add(SIFT_PAGE_DATA_OFFSET) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { read_hdr(p) };
        if !valid_only && (h.flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tree = unsafe { queue_tree(blk, p) };
            merge_min(&mut summary, &tree);
            blk = tree.dir.after;
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { note_page(&mut summary, p, valid_only) };
            blk = h.next_blk;
        }
    }
    Ok(summary)
}

/// FFI entrypoint for `sift_fsm_quarantine_refresh`.
///
/// # Safety
/// `rel`, `root`, `queue` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_quarantine_refresh(
    rel: *mut c_void,
    root: *mut u8,
    queue: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2_pg_phase_visit(PV_QUARANTINE_REFRESH) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { read_hdr(queue) };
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
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                fsmq_ptr(queue, h.nentries).cast::<u8>(),
                (&raw mut dir).cast::<u8>(),
                size_of::<SiftQueueDirectory>(),
            );
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut summary = unsafe { queue_summary(rel, dir.after, false)? };
        note_min(&mut summary, dir.children_min, dir.children_count);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { note_page(&mut summary, queue, false) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let v2_ptr: *mut SiftFsmRootV2 = unsafe {
            root.add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_ROOT_V2_OFF)
                .cast()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*v2_ptr).quarantine_min_safexid = summary.quarantine_min_safexid;
            (*v2_ptr).quarantine_min_count = summary.quarantine_min_count;
        }
        Ok(())
    })
}

pub(crate) unsafe fn quarantine_lag_inner(
    rel: *mut c_void,
    held: u64,
    standby_lag: u64,
) -> Result<u64, SiftError> {
    let nblocks = rel_nblocks(rel)?;
    Ok(fsm_quarantine_lag(nblocks, held, standby_lag))
}

/// FFI entrypoint for `sift_fsm_quarantine_lag`.
///
/// # Safety
/// `rel` and `out_lag` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_quarantine_lag(
    rel: *mut c_void,
    held: u64,
    standby_lag: u64,
    out_lag: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lag = unsafe { quarantine_lag_inner(rel, held, standby_lag)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_lag = lag };
        Ok(())
    })
}

pub(crate) unsafe fn quarantine_peek_inner(
    rel: *mut c_void,
) -> Result<CSiftFsmQuarantinePeek, SiftError> {
    let rp = peek_root(rel)?;
    let mut p = CSiftFsmQuarantinePeek {
        blocks: rp.qblocks,
        min_safexid: rp.min_xid,
        struct_pending_blocks: rp.struct_blocks,
        ..CSiftFsmQuarantinePeek::default()
    };
    if p.blocks > 0 && p.min_safexid == INVALID_FULL_XID {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        p.min_safexid = unsafe { queue_summary(rel, rp.qhead, true)? }.quarantine_min_safexid;
    }
    if p.struct_pending_blocks > 0 && rp.struct_head != INVALID_BLOCK_NUMBER {
        let sh = peek_struct_head(rel, rp.struct_head)?;
        let (reader_blocked, replay_blocked) = eval_struct_head_block(
            sh.floor,
            sh.first_epoch,
            sh.page_lsn,
            sh.pflags,
            sh.needs_wal_live,
            sh.replayed,
            rp.root_lsn,
            rp.has_fence,
            rp.fence_epoch,
            rp.fence_lsn,
        );
        p.struct_reader_blocked = reader_blocked;
        p.struct_replay_blocked = replay_blocked;
    }
    if p.blocks == 0 {
        return Ok(p);
    }
    let mut dummy_lag = 0u64;
    crate::guard::host_try(|eb| unsafe {
        sift_f2_pg_horizon_try(
            rel,
            &mut p.horizon,
            &mut p.vacuum_reading,
            &mut dummy_lag,
            eb,
        )
    })?;
    p.feedback_horizon = unsafe { sift_f2_pg_feedback_horizon() };
    p.standby_horizon = if unsafe { sift_f2_pg_standby_streams() } {
        let mut sh = 0u64;
        crate::guard::host_try(|eb| unsafe {
            sift_f2_pg_standby_safe_horizon_try(rel, &mut sh, eb)
        })?;
        sh
    } else {
        0
    };
    Ok(p)
}

/// FFI entrypoint for `sift_fsm_quarantine_peek`.
///
/// # Safety
/// `rel` and `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_quarantine_peek(
    rel: *mut c_void,
    out: *mut CSiftFsmQuarantinePeek,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { quarantine_peek_inner(rel)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = p };
        Ok(())
    })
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

pub(super) unsafe fn reclaim_blocker_inner(
    rel: *mut c_void,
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

/// FFI entrypoint for `sift_fsm_reclaim_blocker`.
///
/// # Safety
/// `rel`, `p`, `out_str` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_reclaim_blocker(
    rel: *mut c_void,
    p: *const CSiftFsmQuarantinePeek,
    out_str: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { reclaim_blocker_inner(rel, &*p)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_str = s.as_ptr() };
        Ok(())
    })
}

pub(super) unsafe fn tail_blocker_inner(rel: *mut c_void) -> Result<c_int, SiftError> {
    let nblocks = rel_nblocks(rel)?;
    let mut eb = SiftErrBuf::default();
    if nblocks <= 2 {
        return Ok(SIFT_SHRINK_OPEN);
    }
    let hw = read_meta_hw(rel)?;
    let hrel = rel.cast::<HostRel>();
    let mut eff_hw = hw;
    if hw > nblocks {
        let st3 =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_fsm_effective_high_water(hrel, hw, nblocks, &mut eff_hw, &mut eb) };
        if st3 != SiftStatus::Ok {
            return Err(err_from_buf(st3, &eb));
        }
    }
    let mut stats = CSiftFsmStats::default();
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_fsm_stats_fast(hrel, &mut stats, eb) }
    })?;
    let reusable: u64 = stats.class_blocks.iter().sum();
    if reusable == 0 || !tail_enough(reusable, eff_hw, false) {
        return Ok(SIFT_SHRINK_OPEN);
    }
    let mut end_slab = false;
    let mut tail = 0u64;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { sift_rs_fsm_tail_blocks_and_slab(hrel, hw, nblocks, &mut end_slab, &mut tail, eb) }
    })?;
    Ok(c_int::from(
        eval_tail_blocker(nblocks, eff_hw, reusable, tail, end_slab) as u16,
    ))
}

/// FFI entrypoint for `sift_fsm_tail_blocker`.
///
/// # Safety
/// `rel` and `out_blk` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_tail_blocker(
    rel: *mut c_void,
    out_blk: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let b = unsafe { tail_blocker_inner(rel)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blk = b };
        Ok(())
    })
}

/// FFI entrypoint for `sift_fsm_shrink_block`.
///
/// # Safety
/// `rel` and `out_blk` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_shrink_block(
    rel: *mut c_void,
    shrink_blocked: u16,
    out_blk: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { quarantine_peek_inner(rel)? };
        let nblocks = rel_nblocks(rel)?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let standby_blocks = unsafe { sift_f2_pg_standby_blocks_tail() };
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
        ) as c_int;
        if res == SIFT_SHRINK_OPEN {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            res = unsafe { tail_blocker_inner(rel)? };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blk = res };
        Ok(())
    })
}
