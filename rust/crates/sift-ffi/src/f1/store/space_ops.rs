//! Exported C-ABI entrypoints for `src/core/f1/space/{say,move,space}.c` (all 3 deleted),
//! backed by `core_space` and `sift-f1-store::dir_substrate::space`.

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::space::{TRUNCATE_FRACTION, TRUNCATE_MIN_BLOCKS};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;

use crate::f1::common::err_from_buf;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::store::relocate::RsShrinkLayout;
use crate::f1::store::shrink_layout::{
    sift_rs_f1_shrink_layout, sift_store_shrink_above, sift_store_shrink_layout_free,
};
use crate::f1::store::space::{
    CUT_BUSY, CUT_BUSY_MS, CUT_FALLBACK, CUT_NOWAIT, SHRINK_SHARE, SIFT_SHRINK_OPEN, SKIP_FALLBACK,
    SPACE_COPIED, SPACE_QUANTUM, SPACE_RESUME, SPACE_ROUNDS, cut_locked, cut_skipped, free_stats,
    lock_for_cut, note_shrink, online_cut, online_cut_wanted, rel_nblocks, seg_extents,
    shrink_chain, shrink_fit, shrink_keep, sift_cut_say_relocated, sift_cut_say_truncated,
    sift_f1s_check_interrupts_try, sift_f1s_orphan_sweep_try, sift_f1s_rel_file_is_new,
    sift_f1s_run_shrink_step_try, sift_f1s_standby_streams, sift_f1s_store_tail_blocks_try,
    sift_f1s_store_truncate_try, sift_f1s_unlock_rel, sift_vacuum_rewrite_cap,
    sift_xid_unassignable, space_budget_rs, worth,
};
use crate::ffi_guard;

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_standby_streams() -> bool {
    // SAFETY: queries standby streaming state.
    unsafe { sift_f1s_standby_streams() }
}

/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_file_is_new(rel: *mut c_void) -> bool {
    // SAFETY: inspects `rd_createSubid` / `rd_firstRelfilelocatorSubid`.
    unsafe { sift_f1s_rel_file_is_new(rel) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_cut_nowait(on: bool) {
    CUT_NOWAIT.with(|c| c.set(on));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_cut_lock_busy() -> bool {
    CUT_BUSY.with(Cell::get)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_online_fallback(on: bool) {
    CUT_FALLBACK.with(|c| c.set(on));
    if !on {
        CUT_BUSY.with(|c| c.set(false));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_space_worth(blocks: i64, nblocks: u32) -> bool {
    worth(blocks, nblocks)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_orphan_sweep`.
pub(crate) unsafe fn sift_rs_f1_orphan_sweep(
    index: *mut c_void,
    freed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs orphan sweep under SIFT_HOST_TRY.
    unsafe { crate::guard::run_host_try(err, |eb| sift_f1s_orphan_sweep_try(index, freed_out, eb)) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_report_fallback`.
pub(crate) unsafe fn sift_rs_f1_report_fallback(
    index: *mut c_void,
    elevel: i32,
    moved: u64,
    freed: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        cut_skipped(
            index,
            c"index".as_ptr(),
            elevel,
            SKIP_FALLBACK,
            (moved / (SIFT_BLCKSZ as u64)) as i64,
            CUT_BUSY_MS.with(Cell::get),
            i64::from(freed),
        );
        note_shrink(index, SIFT_SHRINK_OPEN, freed > 0)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_truncate`.
pub(crate) unsafe fn sift_rs_f1_maint_truncate(
    index: *mut c_void,
    elevel: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks whether XID can be assigned.
        if unsafe { sift_xid_unassignable() } {
            return Ok(());
        }
        if online_cut_wanted(index) {
            let _ = online_cut(index, elevel)?;
            return Ok(());
        }
        let mut tail = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: queries tail blocks.
            unsafe { sift_f1s_store_tail_blocks_try(index, &mut tail, eb) }
        })?;
        let nb = rel_nblocks(index)?;
        if tail == 0 || (tail < TRUNCATE_MIN_BLOCKS && tail < nb / TRUNCATE_FRACTION) {
            return Ok(());
        }
        let held = lock_for_cut(index, c"index".as_ptr(), elevel)?;
        if held == 0 {
            return Ok(());
        }
        let mut freed = 0u32;
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: truncates file under `held` lock.
        let st2 = unsafe { sift_f1s_store_truncate_try(index, &mut freed, &mut eb2) };
        // SAFETY: always unlocks relation.
        unsafe { sift_f1s_unlock_rel(index, held) };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb2));
        }
        if freed > 0 {
            // SAFETY: logs truncation line.
            unsafe { sift_cut_say_truncated(index, c"index".as_ptr(), elevel, freed, false) };
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_shrink_target`.
pub(crate) unsafe fn sift_rs_f1_shrink_target(
    rel: *mut c_void,
    movable_out: *mut i64,
    keep_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let dir = crate::f1::store::space::dir_read_snap(rel)?;
        let hwm = dir.hwm;
        let mut l: *mut RsShrinkLayout = ptr::null_mut();
        crate::guard::host_try(|eb2| {
            // SAFETY: computes shrink layout while `dir.snap` is alive.
            unsafe { sift_rs_f1_shrink_layout(rel, dir.snap, &mut l, eb2) }
        })?;
        drop(dir);
        let keep = shrink_fit(l, hwm);
        // SAFETY: computes movable blocks above `keep` and frees layout.
        let mov = unsafe {
            let m = sift_store_shrink_above(l, keep);
            sift_store_shrink_layout_free(l);
            m
        };
        // SAFETY: output pointers are writable.
        unsafe {
            *movable_out = mov;
            *keep_out = keep;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_buffer_above_shrink`.
pub(crate) unsafe fn sift_rs_f1_buffer_above_shrink(
    rel: *mut c_void,
    above_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let dir = crate::f1::store::space::dir_read_snap(rel)?;
        let hwm = dir.hwm;
        let keep_res = shrink_keep(rel, dir.snap, hwm);
        let segs_vec = dir.segs.clone();
        drop(dir);
        let keep = keep_res?;
        let mut above = false;
        let mut wbuf_blocks = 0u64;
        if keep < hwm {
            for s in &segs_vec {
                if s.kind == SiftSegKind::Immutable as u8 {
                    continue;
                }
                let (ext, raw, _) = seg_extents(rel, s)?;
                // SAFETY: frees PG extent array.
                unsafe { crate::f1::common::pg_free(raw.cast::<c_void>()) };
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
        // SAFETY: `above_out` is writable.
        unsafe { *above_out = above };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_shrink`.
pub(crate) unsafe fn sift_rs_f1_maint_shrink(
    rel: *mut c_void,
    elevel: i32,
    total_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !online_cut_wanted(rel) {
            // SAFETY: `total_out` is writable.
            unsafe { *total_out = 0 };
            return Ok(());
        }
        let nb = rel_nblocks(rel)?;
        // SAFETY: reads `sift.vacuum_rewrite_limit`.
        let cap = unsafe { sift_vacuum_rewrite_cap() };
        let mut budget = (u64::from(nb) * (SIFT_BLCKSZ as u64) / SHRINK_SHARE).min(cap);
        let mut total = 0u64;
        while budget > 0 {
            let dir = crate::f1::store::space::dir_read_snap(rel)?;
            if dir.backoff {
                break;
            }
            let hwm = dir.hwm;
            let keep_res = shrink_keep(rel, dir.snap, hwm);
            let (segs_vec, chain_vec) = (dir.segs.clone(), dir.chain.clone());
            drop(dir);
            let keep = keep_res?;
            if keep >= hwm {
                break;
            }
            let mut cands: Vec<(u64, u32)> = Vec::new();
            for s in &segs_vec {
                if s.kind != SiftSegKind::Immutable as u8 {
                    continue;
                }
                let (ext, raw, _) = seg_extents(rel, s)?;
                // SAFETY: frees PG extent array.
                unsafe { crate::f1::common::pg_free(raw.cast::<c_void>()) };
                let end = ext.iter().map(|e| e.start + e.nblocks).max().unwrap_or(0);
                if end > keep {
                    cands.push((s.generation, end));
                }
            }
            cands.sort_unstable_by_key(|b| core::cmp::Reverse(b.1));
            let mut moved = 0u64;
            for (g, _) in cands {
                let Some(e) = segs_vec.iter().find(|x| x.generation == g) else {
                    break;
                };
                let mut done = false;
                let mut written = 0u64;
                crate::guard::host_try(|eb2| {
                    // SAFETY: executes shrink step under SIFT_HOST_TRY.
                    unsafe {
                        sift_f1s_run_shrink_step_try(
                            rel,
                            e,
                            keep,
                            budget,
                            &mut done,
                            &mut written,
                            eb2,
                        )
                    }
                })?;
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
            crate::guard::host_try(|eb3| {
                // SAFETY: checks interrupts under SIFT_HOST_TRY.
                unsafe { sift_f1s_check_interrupts_try(eb3) }
            })?;
        }
        if total > 0 {
            // SAFETY: logs relocation line.
            unsafe { sift_cut_say_relocated(rel, elevel, total) };
        }
        // SAFETY: `total_out` is writable.
        unsafe { *total_out = total };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_space_budget`.
pub(crate) unsafe fn sift_rs_f1_space_budget(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: i32,
    budget: u64,
    freed_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let freed = space_budget_rs(rel, relocate_page, elevel, budget)?;
        // SAFETY: `freed_out` is writable.
        unsafe { *freed_out = freed };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_cut_released`.
pub(crate) unsafe fn sift_rs_f1_cut_released(
    rel: *mut c_void,
    elevel: i32,
    freed_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        SPACE_COPIED.with(|c| c.set(0));
        CUT_BUSY.with(|c| c.set(false));
        let freed = if online_cut_wanted(rel) {
            online_cut(rel, elevel)?
        } else {
            cut_locked(rel, ptr::null(), elevel, 0)?
        };
        // SAFETY: `freed_out` is writable.
        unsafe { *freed_out = freed };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_maint_space_rounds`.
pub(crate) unsafe fn sift_rs_f1_space_rounds(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: i32,
    mut budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nb0 = rel_nblocks(rel)?;
        budget = budget.min(u64::from(nb0) * (SIFT_BLCKSZ as u64));
        let quantum = SPACE_QUANTUM.max(budget / (SPACE_ROUNDS as u64));
        SPACE_RESUME.with(|c| c.set(false));
        let res = (|| -> Result<(), SiftError> {
            let mut copied = 0u64;
            for _ in 0..SPACE_ROUNDS {
                let freed = space_budget_rs(
                    rel,
                    relocate_page,
                    elevel,
                    budget.saturating_sub(copied).min(quantum),
                )?;
                let round_copied = SPACE_COPIED.with(Cell::get);
                copied += round_copied;
                let nb = rel_nblocks(rel)?;
                if budget == 0
                    || copied >= budget
                    || (round_copied == 0 && !worth(i64::from(freed), nb + freed))
                {
                    break;
                }
                SPACE_RESUME.with(|c| c.set(round_copied > 0));
                crate::guard::host_try(|eb| {
                    // SAFETY: checks interrupts under SIFT_HOST_TRY.
                    unsafe { sift_f1s_check_interrupts_try(eb) }
                })?;
            }
            Ok(())
        })();
        SPACE_RESUME.with(|c| c.set(false));
        res
    })
}
