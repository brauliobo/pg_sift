use crate::abi::consts::EXCLUSIVE_LOCK;
use crate::consts::SIFT_BLCKSZ;
pub(crate) use crate::consts::SKIP_FALLBACK;
use crate::consts::{SHRINK_BLOCKED_BY_LOCK, SIFT_TBL_SEG_TOMB, SKIP_LOCK, SKIP_SNAPSHOT, SKIP_STANDBY};
pub(crate) use crate::host::sift_vacuum_rewrite_cap;
use crate::pg::externs::sift_xid_unassignable;
use crate::store::fl::{store_free_below_rs, store_free_profile_rs, try_store_free_stats};
use crate::store::freelist_ops::sift_store_cut_online;
use crate::store::relocate::RsShrinkLayout;
pub(crate) use crate::store::shims::sift_store_space_exclusive;
pub(crate) use crate::store::shims::{
    sift_cut_say_relocated, sift_cut_say_truncated, sift_f1s_check_interrupts_try, sift_f1s_cut_lock_try,
    sift_f1s_dir_free, sift_f1s_dir_read_try, sift_f1s_imm_extents_rs, sift_f1s_lane_extents_try,
    sift_f1s_lock_for_cut_try, sift_f1s_note_shrink_try, sift_f1s_online_fallback_possible, sift_f1s_orphan_sweep_try,
    sift_f1s_rel_file_is_new, sift_f1s_rel_is_index, sift_f1s_run_chain_step_try, sift_f1s_run_move_step_try,
    sift_f1s_run_shift_step_try, sift_f1s_run_shrink_step_try, sift_f1s_say_skipped, sift_f1s_skip_level,
    sift_f1s_space_test_point, sift_f1s_standby_streams, sift_f1s_store_tail_blocks_try, sift_f1s_store_truncate_try,
    sift_f1s_test_space_error_try, sift_f1s_unlock_rel,
};
use crate::store::shrink_layout::{sift_rs_f1_shrink_layout, sift_store_shrink_fits};
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use core::cell::Cell;
use core::ffi::{CStr, c_void};
use sift_abi::HostRel;
use sift_f1_store::dir_substrate::space::{TRUNCATE_FRACTION, TRUNCATE_MIN_BLOCKS, space_worth};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;
use sift_pg_base::host_result;
const SPACE_MIN_RUN: u32 = 16;
const SPACE_SMALL_RUN_FRACTION: i64 = 5;
pub(crate) const SPACE_ROUNDS: usize = 64;
pub(crate) const SPACE_QUANTUM: u64 = 16 << 20;
pub(crate) const SHRINK_SHARE: u64 = 4;
const SPACE_CHAIN_SPARE: u32 = 3;
pub(crate) use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
sift_pg_base::pg_backend_local! {
    pub(crate) static CUT_NOWAIT: Cell<bool> = const { Cell::new(false) };
    static CUT_WHY: Cell<u16> = const { Cell::new(SIFT_SHRINK_OPEN) };
    pub(crate) static CUT_BUSY: Cell<bool> = const { Cell::new(false) };
    pub(crate) static CUT_BUSY_MS: Cell<i32> = const { Cell::new(0) };
    pub(crate) static CUT_FALLBACK: Cell<bool> = const { Cell::new(false) };
    pub(crate) static SPACE_COPIED: Cell<u64> = const { Cell::new(0) };
    pub(crate) static SPACE_RESUME: Cell<bool> = const { Cell::new(false) };
}
pub use sift_pg_base::abi::engine::CFreeStats;
#[derive(Copy, Clone)]
struct SpaceSeg {
    generation: u64,
    blocks: u64,
    end: u32,
}
struct FreeProfileGuard(*mut c_void);
impl FreeProfileGuard {
    fn open(rel: &HostRel, min_run: u32) -> Result<Self, SiftError> {
        Ok(Self(store_free_profile_rs(rel, min_run)?))
    }
    fn below(&self, limit: u32) -> i64 {
        unsafe { crate::core::freelist_profile::sift_free_profile_below(self.0.cast(), limit) }
    }
}
impl Drop for FreeProfileGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { crate::core::freelist_profile::sift_free_profile_free(self.0.cast()) };
        }
    }
}
#[inline]
pub(crate) fn worth(blocks: i64, nblocks: u32) -> bool {
    if blocks <= 0 {
        return false;
    }
    let b = blocks as u64;
    space_worth(b, nblocks) || b >= u64::from(nblocks / TRUNCATE_FRACTION)
}
#[inline]
fn cut_what(rel: &HostRel) -> &'static CStr {
    if sift_f1s_rel_is_index(rel) { c"index" } else { c"table" }
}
pub(crate) fn online_cut_wanted(rel: &HostRel) -> bool {
    sift_f1s_online_fallback_possible(rel) && (CUT_FALLBACK.with(Cell::get) || sift_f1s_standby_streams())
}
pub(crate) fn cut_skipped(rel: &HostRel, what: &CStr, elevel: i32, why: i32, blocks: i64, waited: i32, more: i64) {
    let lvl = sift_f1s_skip_level(elevel);
    let res = sift_f1s_say_skipped(rel, what, lvl, why, blocks, waited, more);
    CUT_WHY.with(|c| c.set(res));
}
pub(crate) fn rel_nblocks(rel: &HostRel) -> Result<u32, SiftError> {
    crate::store::shims::sift_f1c_rel_nblocks_try(rel)
}
pub(crate) fn free_stats(rel: &HostRel) -> Result<CFreeStats, SiftError> {
    try_store_free_stats(rel)
}
pub(crate) fn note_shrink(rel: &HostRel, why: u16, shrunk: bool) -> Result<(), SiftError> {
    sift_f1s_note_shrink_try(rel, why, shrunk)
}
pub(crate) fn lock_for_cut(rel: &HostRel, what: &CStr, elevel: i32) -> Result<i32, SiftError> {
    let (mode, waited, standby) = sift_f1s_lock_for_cut_try(rel, CUT_NOWAIT.with(Cell::get))?;
    if standby {
        let fs = free_stats(rel)?;
        cut_skipped(rel, what, elevel, SKIP_STANDBY, fs.blocks, 0, 0);
        return Ok(0);
    }
    if mode == 0 {
        if sift_f1s_online_fallback_possible(rel) {
            CUT_BUSY.with(|c| c.set(true));
            CUT_BUSY_MS.with(|c| c.set(waited));
            CUT_WHY.with(|c| c.set(SHRINK_BLOCKED_BY_LOCK));
        } else {
            let fs = free_stats(rel)?;
            cut_skipped(rel, what, elevel, SKIP_LOCK, fs.blocks, waited, 0);
        }
    }
    Ok(mode)
}
pub(crate) fn online_cut(index: &HostRel, elevel: i32) -> Result<u32, SiftError> {
    CUT_WHY.with(|c| c.set(SIFT_SHRINK_OPEN));
    sift_store_cut_online(true);
    let res = (|| -> Result<u32, SiftError> {
        let tail = sift_f1s_store_tail_blocks_try(index)?;
        let nb = rel_nblocks(index)?;
        if tail > 0 && (tail >= TRUNCATE_MIN_BLOCKS || tail >= nb / TRUNCATE_FRACTION) {
            let (got, waited) = sift_f1s_cut_lock_try(index, EXCLUSIVE_LOCK, CUT_NOWAIT.with(Cell::get))?;
            if got {
                let mut freed = 0u32;
                let result = sift_f1s_store_truncate_try(index).map(|n| freed = n);
                sift_f1s_unlock_rel(index, EXCLUSIVE_LOCK);
                result?;
                return Ok(freed);
            }
            let fs = free_stats(index)?;
            cut_skipped(index, c"index", elevel, SKIP_LOCK, fs.blocks, waited, 0);
            Ok(0)
        } else {
            let fs = free_stats(index)?;
            if worth(fs.blocks - fs.reusable, nb) {
                cut_skipped(index, c"index", elevel, SKIP_SNAPSHOT, fs.blocks - fs.reusable, 0, 0);
            }
            Ok(0)
        }
    })();
    sift_store_cut_online(false);
    let freed = res?;
    note_shrink(index, CUT_WHY.with(Cell::get), freed > 0)?;
    if freed > 0 {
        sift_cut_say_truncated(index, c"index", elevel, freed, true);
    }
    Ok(freed)
}
pub(crate) fn seg_extents(rel: &HostRel, e: &CSiftSegEntry) -> Result<Vec<CSiftExtent>, SiftError> {
    unsafe {
        let (ext_p, n) = if e.kind == SiftSegKind::Immutable as u8 {
            sift_f1s_imm_extents_rs(rel, e)?
        } else {
            sift_f1s_lane_extents_try(rel, e)?
        };
        let v = if n > 0 && !ext_p.is_null() {
            let out = crate::guard::opt_slice(ext_p, n.max(0) as usize).to_vec();
            crate::common::pg_free(ext_p);
            out
        } else {
            Vec::new()
        };
        Ok(v)
    }
}
fn space_segments(rel: &HostRel, segs: &[CSiftSegEntry]) -> Result<Vec<SpaceSeg>, SiftError> {
    let mut out = Vec::with_capacity(segs.len());
    for s in segs {
        let ext = seg_extents(rel, s)?;
        let blocks: u64 = ext.iter().map(|e| u64::from(e.nblocks)).sum();
        let end = ext.iter().map(|e| e.start + e.nblocks).max().unwrap_or(0);
        out.push(SpaceSeg { generation: s.generation, blocks, end });
    }
    sift_host::sort::sort_unstable_by_key(&mut out[..], |b| core::cmp::Reverse(b.end));
    Ok(out)
}
fn space_plan_pass(
    rel: &HostRel,
    hwm: u32,
    budget: u64,
    segs: &[SpaceSeg],
    min_run: u32,
) -> Result<(usize, i64, u32), SiftError> {
    let fp = FreeProfileGuard::open(rel, min_run)?;
    let top = segs.first().map_or(0, |s| s.end);
    let (mut best, mut step, mut moved, mut gain) = (0usize, 0usize, 0u64, 0i64);
    let (mut all, mut limit, mut step_limit) = (0i64, 0u32, 0u32);
    for j in 1..=segs.len() {
        let mut end = if j < segs.len() { segs[j].end } else { 0 };
        moved += segs[j - 1].blocks;
        if fp.below(hwm) < moved as i64 {
            break;
        }
        let lo =
            sift_host::sort::partition_point_usize(0, hwm as usize, |mid| fp.below(mid as u32) < moved as i64) as u32;
        end = end.max(lo);
        let net = i64::from(top) - i64::from(end);
        all = all.max(net);
        if moved * (SIFT_BLCKSZ as u64) > budget {
            continue;
        }
        step = j;
        step_limit = end;
        if net > gain {
            gain = net;
            best = j;
            limit = end;
        }
    }
    if worth(gain, hwm) {
        return Ok((best, gain, limit));
    }
    if step > 0 && worth(all, hwm) && step_limit < top {
        return Ok((step, gain, step_limit));
    }
    Ok((0, gain, limit))
}
pub(crate) fn shrink_fit(l: &RsShrinkLayout, hwm: u32) -> u32 {
    sift_host::sort::partition_point_usize(0, hwm as usize, |mid| {
        !sift_store_shrink_fits(l, mid as u32, SPACE_CHAIN_SPARE)
    }) as u32
}
pub(crate) fn shrink_keep(rel: &HostRel, segs: &[CSiftSegEntry], chain: &[u32], hwm: u32) -> Result<u32, SiftError> {
    let l = sift_rs_f1_shrink_layout(rel, segs, chain)?;
    let keep = shrink_fit(&l, hwm);
    Ok(if worth(i64::from(hwm) - i64::from(keep), hwm) { keep } else { hwm })
}
pub(crate) fn shrink_chain(rel: &HostRel, chain: &[u32], keep: u32) -> Result<u64, SiftError> {
    let above = chain.iter().filter(|&&b| b >= keep).count() as u64;
    if above == 0 {
        return Ok(0);
    }
    let (done, deferred) = sift_f1s_run_chain_step_try(rel, keep)?;
    Ok(if done && !deferred { above * (SIFT_BLCKSZ as u64) } else { 0 })
}
pub(crate) struct DirSnapGuard {
    pub(crate) snap: *mut c_void,
    pub(crate) hwm: u32,
    pub(crate) backoff: bool,
    pub(crate) segs: Vec<CSiftSegEntry>,
    pub(crate) chain: Vec<u32>,
}
impl Drop for DirSnapGuard {
    fn drop(&mut self) {
        if !self.snap.is_null() {
            unsafe { sift_f1s_dir_free(self.snap.cast()) };
        }
    }
}
pub(crate) fn dir_read_snap(rel: &HostRel) -> Result<DirSnapGuard, SiftError> {
    unsafe {
        let d = sift_f1s_dir_read_try(rel)?;
        let segs = crate::guard::opt_slice(d.segs, d.nsegs.max(0) as usize).to_vec();
        let chain = crate::guard::opt_slice(d.chain, d.nchain.max(0) as usize).to_vec();
        Ok(DirSnapGuard { snap: d.snap, hwm: d.hwm, backoff: d.in_backoff, segs, chain })
    }
}
#[cfg(feature = "testing")]
pub fn relocate_test(rel: &HostRel, recut: u64) -> Result<bool, SiftError> {
    let dir = dir_read_snap(rel)?;
    let mut best = None;
    let mut top = 0;
    for entry in dir.segs.iter().filter(|e| e.kind == SiftSegKind::Immutable as u8) {
        let release = seg_extents(rel, entry)?;
        let end = release.iter().map(|e| e.start + e.nblocks).max().unwrap_or(0);
        if end > top {
            top = end;
            best = Some((entry, release));
        }
    }
    let Some((entry, release)) = best else { return Ok(false) };
    sift_store_space_exclusive(true);
    let result = crate::store::freelist_ops::recycle_rel(rel)
        .and_then(|_| sift_f1s_run_move_step_try(rel, entry, &release, dir.hwm, u64::MAX, recut));
    sift_store_space_exclusive(false);
    result.map(|(_, written, _)| written > 0)
}
fn space_relocate(rel: &HostRel, mut budget: u64) -> Result<(), SiftError> {
    while budget > 0 {
        let dir = dir_read_snap(rel)?;
        let (hwm, backoff, segs_vec) = (dir.hwm, dir.backoff, dir.segs.clone());
        drop(dir);
        if backoff {
            break;
        }
        let ssegs = space_segments(rel, &segs_vec)?;
        let (mut n, _gain, mut limit) = space_plan_pass(rel, hwm, budget, &ssegs, SPACE_MIN_RUN)?;
        if n == 0 && !ssegs.is_empty() {
            let fb = store_free_below_rs(rel, ssegs[0].end, 1)?;
            if fb * SPACE_SMALL_RUN_FRACTION >= i64::from(ssegs[0].end) {
                let (n2, _, lim2) = space_plan_pass(rel, hwm, budget, &ssegs, 1)?;
                n = n2;
                limit = lim2;
            }
        }
        if n == 0 {
            let Some(top_s) = ssegs.first() else { break };
            let Some(e) = segs_vec.iter().find(|x| x.generation == top_s.generation) else {
                break;
            };
            if e.kind != SiftSegKind::Immutable as u8 {
                break;
            }
            if !SPACE_RESUME.with(Cell::get) && SPACE_COPIED.with(Cell::get) == 0 {
                let fb = store_free_below_rs(rel, top_s.end, SPACE_MIN_RUN)?;
                if !worth(fb, hwm) {
                    let min_run = (top_s.blocks.min(u64::from(SPACE_MIN_RUN)) as u32).max(1);
                    if min_run >= SPACE_MIN_RUN {
                        break;
                    }
                    let fb2 = store_free_below_rs(rel, top_s.end, min_run)?;
                    if fb2 * SPACE_SMALL_RUN_FRACTION < i64::from(top_s.end) {
                        break;
                    }
                }
            }
            let (done, written) = sift_f1s_run_shift_step_try(rel, e, budget)?;
            if !done || written == 0 {
                break;
            }
            budget = budget.saturating_sub(written);
            SPACE_COPIED.with(|c| c.set(c.get() + written));
            sift_f1s_space_test_point(4);
            continue;
        }
        for target in ssegs.iter().take(n) {
            let dir2 = dir_read_snap(rel)?;
            let e_opt = dir2.segs.iter().find(|x| x.generation == target.generation).copied();
            drop(dir2);
            let Some(e) = e_opt else { continue };
            let ext_v = seg_extents(rel, &e)?;
            let (done, written, new_hdr) = sift_f1s_run_move_step_try(rel, &e, &ext_v, limit, budget, 0)?;
            if !done || written == 0 {
                return Ok(());
            }
            if e.kind == SiftSegKind::WbufOpen as u8 && (e.flags & SIFT_TBL_SEG_TOMB) == 0 {
                sift_f1s_test_space_error_try(e.header_blk, new_hdr)?;
            }
            sift_f1s_space_test_point(2);
            budget = budget.saturating_sub(written);
            SPACE_COPIED.with(|c| c.set(c.get() + written));
            host_result!(sift_f1s_check_interrupts_try())?;
        }
    }
    Ok(())
}
fn space_chain(rel: &HostRel) -> Result<u64, SiftError> {
    let dir = dir_read_snap(rel)?;
    let (hwm, segs_vec, chain_vec) = (dir.hwm, dir.segs.clone(), dir.chain.clone());
    drop(dir);
    let lo = if !chain_vec.is_empty() {
        let ssegs = space_segments(rel, &segs_vec)?;
        ssegs.first().map_or(0, |s| s.end)
    } else {
        0
    };
    let hi = if !chain_vec.is_empty() { hwm } else { 0 };
    let fp = FreeProfileGuard::open(rel, 1)?;
    let lo = sift_host::sort::partition_point_usize(lo as usize, hi as usize, |mid| {
        let mid = mid as u32;
        let above = chain_vec.iter().filter(|&&b| b >= mid).count();
        let need = if above > 0 { (above * 2 + SPACE_CHAIN_SPARE as usize).min(chain_vec.len() + 1) as i64 } else { 0 };
        fp.below(mid) < need
    }) as u32;
    drop(fp);
    shrink_chain(rel, &chain_vec, lo)
}
pub(crate) fn cut_locked(rel: &HostRel, elevel: i32, budget: u64) -> Result<u32, SiftError> {
    CUT_WHY.with(|c| c.set(SIFT_SHRINK_OPEN));
    let what = cut_what(rel);
    let held = lock_for_cut(rel, what, elevel)?;
    if held == 0 {
        note_shrink(rel, CUT_WHY.with(Cell::get), false)?;
        return Ok(0);
    }
    sift_store_space_exclusive(true);
    let res = (|| -> Result<u32, SiftError> {
        if budget > 0 {
            let _ = crate::store::freelist_ops::recycle_rel(rel)?;
            sift_f1s_space_test_point(1);
            space_relocate(rel, budget)?;
            let cmoved = space_chain(rel)?;
            SPACE_COPIED.with(|c| c.set(c.get() + cmoved));
        }
        sift_f1s_store_truncate_try(rel)
    })();
    sift_store_space_exclusive(false);
    sift_f1s_unlock_rel(rel, held);
    let freed = res?;
    note_shrink(rel, SIFT_SHRINK_OPEN, freed > 0)?;
    if freed > 0 {
        sift_cut_say_truncated(rel, what, elevel, freed, false);
    }
    Ok(freed)
}
pub(crate) fn space_budget_rs(rel: &HostRel, elevel: i32, mut budget: u64) -> Result<u32, SiftError> {
    if unsafe { sift_xid_unassignable() } {
        return Ok(0);
    }
    SPACE_COPIED.with(|c| c.set(0));
    CUT_BUSY.with(|c| c.set(false));
    if online_cut_wanted(rel) {
        return online_cut(rel, elevel);
    }
    let nblocks = rel_nblocks(rel)?;
    budget = budget.min(u64::from(nblocks) * (SIFT_BLCKSZ as u64));
    let tail = sift_f1s_store_tail_blocks_try(rel)?;
    let fs = free_stats(rel)?;
    if !worth(i64::from(tail), nblocks) && !(budget > 0 && (SPACE_RESUME.with(Cell::get) || worth(fs.blocks, nblocks)))
    {
        note_shrink(rel, SIFT_SHRINK_OPEN, false)?;
        return Ok(0);
    }
    cut_locked(rel, elevel, budget)
}
