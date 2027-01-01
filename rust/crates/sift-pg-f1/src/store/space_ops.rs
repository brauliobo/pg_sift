use crate::consts::SIFT_BLCKSZ;
use crate::pg::externs::sift_xid_unassignable;
use crate::store::shrink_layout::{sift_rs_f1_shrink_layout, sift_store_shrink_above};
use crate::store::space::{
    CUT_BUSY, CUT_BUSY_MS, CUT_FALLBACK, CUT_NOWAIT, SHRINK_SHARE, SIFT_SHRINK_OPEN, SKIP_FALLBACK, SPACE_COPIED,
    SPACE_QUANTUM, SPACE_RESUME, SPACE_ROUNDS, cut_locked, cut_skipped, free_stats, lock_for_cut, note_shrink,
    online_cut, online_cut_wanted, rel_nblocks, seg_extents, shrink_chain, shrink_fit, shrink_keep,
    sift_cut_say_relocated, sift_cut_say_truncated, sift_f1s_check_interrupts_try, sift_f1s_orphan_sweep_try,
    sift_f1s_rel_file_is_new, sift_f1s_run_shrink_step_try, sift_f1s_standby_streams, sift_f1s_store_tail_blocks_try,
    sift_f1s_store_truncate_try, sift_f1s_unlock_rel, sift_vacuum_rewrite_cap, space_budget_rs, worth,
};
use core::cell::Cell;
use sift_abi::HostRel;
use sift_f1_store::dir_substrate::space::{TRUNCATE_FRACTION, TRUNCATE_MIN_BLOCKS};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;
pub extern "C" fn sift_maint_standby_streams() -> bool {
    sift_f1s_standby_streams()
}
pub unsafe extern "C" fn sift_maint_file_is_new(rel: *mut HostRel) -> bool {
    sift_f1s_rel_file_is_new(unsafe { &*rel })
}
pub fn sift_maint_cut_nowait(on: bool) {
    CUT_NOWAIT.with(|c| c.set(on));
}
pub fn sift_maint_cut_lock_busy() -> bool {
    CUT_BUSY.with(Cell::get)
}
pub extern "C" fn sift_maint_online_fallback(on: bool) {
    CUT_FALLBACK.with(|c| c.set(on));
    if !on {
        CUT_BUSY.with(|c| c.set(false));
    }
}
pub fn sift_maint_space_worth(blocks: i64, nblocks: u32) -> bool {
    worth(blocks, nblocks)
}
pub(crate) fn sift_rs_f1_orphan_sweep(index: &HostRel) -> Result<i64, SiftError> {
    sift_f1s_orphan_sweep_try(index)
}
pub(crate) fn sift_rs_f1_report_fallback(
    index: &HostRel,
    elevel: i32,
    moved: u64,
    freed: u32,
) -> Result<(), SiftError> {
    cut_skipped(
        index,
        c"index",
        elevel,
        SKIP_FALLBACK,
        (moved / (SIFT_BLCKSZ as u64)) as i64,
        CUT_BUSY_MS.with(Cell::get),
        i64::from(freed),
    );
    note_shrink(index, SIFT_SHRINK_OPEN, freed > 0)
}
pub fn sift_rs_f1_maint_truncate(rel: &HostRel, elevel: i32) -> Result<(), SiftError> {
    if unsafe { sift_xid_unassignable() } {
        return Ok(());
    }
    if online_cut_wanted(rel) {
        let _ = online_cut(rel, elevel)?;
        return Ok(());
    }
    let tail = sift_f1s_store_tail_blocks_try(rel)?;
    let nb = rel_nblocks(rel)?;
    if tail == 0 || (tail < TRUNCATE_MIN_BLOCKS && tail < nb / TRUNCATE_FRACTION) {
        return Ok(());
    }
    let held = lock_for_cut(rel, c"index", elevel)?;
    if held == 0 {
        return Ok(());
    }
    let mut freed = 0u32;
    let result = sift_f1s_store_truncate_try(rel).map(|n| freed = n);
    sift_f1s_unlock_rel(rel, held);
    result?;
    if freed > 0 {
        sift_cut_say_truncated(rel, c"index", elevel, freed, false);
    }
    Ok(())
}
pub(crate) fn sift_rs_f1_shrink_target(rel: &HostRel) -> Result<(i64, u32), SiftError> {
    let dir = crate::store::space::dir_read_snap(rel)?;
    let (hwm, segs, chain) = (dir.hwm, dir.segs.clone(), dir.chain.clone());
    drop(dir);
    let l = sift_rs_f1_shrink_layout(rel, &segs, &chain)?;
    let keep = shrink_fit(&l, hwm);
    let mov = sift_store_shrink_above(&l, keep);
    Ok((mov, keep))
}
pub(crate) fn sift_rs_f1_buffer_above_shrink(rel: &HostRel) -> Result<bool, SiftError> {
    let dir = crate::store::space::dir_read_snap(rel)?;
    let (hwm, segs_vec, chain_vec) = (dir.hwm, dir.segs.clone(), dir.chain.clone());
    drop(dir);
    let keep = shrink_keep(rel, &segs_vec, &chain_vec, hwm)?;
    let (mut above, mut wbuf_blocks) = (false, 0u64);
    if keep < hwm {
        for s in &segs_vec {
            if s.kind == SiftSegKind::Immutable as u8 {
                continue;
            }
            let ext = seg_extents(rel, s)?;
            for e in &ext {
                above |= e.start + e.nblocks > keep;
                wbuf_blocks += u64::from(e.nblocks);
            }
        }
    }
    if above && !online_cut_wanted(rel) {
        let fs = free_stats(rel)?;
        above = worth(fs.reusable, hwm) && fs.reusable >= wbuf_blocks as i64;
    }
    Ok(above)
}
pub(crate) fn sift_rs_f1_maint_shrink(rel: &HostRel, elevel: i32) -> Result<u64, SiftError> {
    if !online_cut_wanted(rel) {
        return Ok(0);
    }
    let nb = rel_nblocks(rel)?;
    let cap = sift_vacuum_rewrite_cap();
    let mut budget = (u64::from(nb) * (SIFT_BLCKSZ as u64) / SHRINK_SHARE).min(cap);
    let mut total = 0u64;
    while budget > 0 {
        let dir = crate::store::space::dir_read_snap(rel)?;
        if dir.backoff {
            break;
        }
        let (hwm, segs_vec, chain_vec) = (dir.hwm, dir.segs.clone(), dir.chain.clone());
        drop(dir);
        let keep = shrink_keep(rel, &segs_vec, &chain_vec, hwm)?;
        if keep >= hwm {
            break;
        }
        let mut cands: Vec<(u64, u32)> = Vec::new();
        for s in &segs_vec {
            if s.kind != SiftSegKind::Immutable as u8 {
                continue;
            }
            let ext = seg_extents(rel, s)?;
            let end = ext.iter().map(|e| e.start + e.nblocks).max().unwrap_or(0);
            if end > keep {
                cands.push((s.generation, end));
            }
        }
        sift_host::sort::sort_unstable_by_key(&mut cands[..], |b| core::cmp::Reverse(b.1));
        let mut moved = 0u64;
        for (g, _) in cands {
            let Some(e) = segs_vec.iter().find(|x| x.generation == g) else {
                break;
            };
            let (done, written) = sift_f1s_run_shrink_step_try(rel, e, keep, budget)?;
            if !done {
                break;
            }
            moved = written;
            if moved > 0 {
                break;
            }
        }
        if moved == 0 {
            moved = shrink_chain(rel, &chain_vec, keep)?;
        }
        if moved == 0 {
            break;
        }
        budget = budget.saturating_sub(moved);
        total += moved;
        sift_pg_base::host_result!(sift_f1s_check_interrupts_try())?;
    }
    if total > 0 {
        sift_cut_say_relocated(rel, elevel, total);
    }
    Ok(total)
}
pub fn sift_rs_f1_space_budget(rel: &HostRel, elevel: i32, budget: u64) -> Result<u32, SiftError> {
    space_budget_rs(rel, elevel, budget)
}
pub(crate) fn sift_rs_f1_cut_released(rel: &HostRel, elevel: i32) -> Result<u32, SiftError> {
    SPACE_COPIED.with(|c| c.set(0));
    CUT_BUSY.with(|c| c.set(false));
    if online_cut_wanted(rel) { online_cut(rel, elevel) } else { cut_locked(rel, elevel, 0) }
}
pub(crate) fn sift_rs_f1_space_rounds(rel: &HostRel, elevel: i32, mut budget: u64) -> Result<(), SiftError> {
    let nb0 = rel_nblocks(rel)?;
    budget = budget.min(u64::from(nb0) * (SIFT_BLCKSZ as u64));
    let quantum = SPACE_QUANTUM.max(budget / (SPACE_ROUNDS as u64));
    SPACE_RESUME.with(|c| c.set(false));
    let res = (|| -> Result<(), SiftError> {
        let mut copied = 0u64;
        for _ in 0..SPACE_ROUNDS {
            let freed = space_budget_rs(rel, elevel, budget.saturating_sub(copied).min(quantum))?;
            let round_copied = SPACE_COPIED.with(Cell::get);
            copied += round_copied;
            let nb = rel_nblocks(rel)?;
            if budget == 0 || copied >= budget || (round_copied == 0 && !worth(i64::from(freed), nb + freed)) {
                break;
            }
            SPACE_RESUME.with(|c| c.set(round_copied > 0));
            sift_pg_base::host_result!(sift_f1s_check_interrupts_try())?;
        }
        Ok(())
    })();
    SPACE_RESUME.with(|c| c.set(false));
    res
}
