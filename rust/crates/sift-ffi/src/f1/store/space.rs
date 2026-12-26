//! Live C-ABI cutover for `src/core/f1/space/{say,move,space}.c` (all 3 deleted),
//! backed by `sift-f1-store::dir_substrate::space`.

pub(crate) use crate::f1::store::shims::{
    sift_cut_say_relocated, sift_cut_say_truncated, sift_f1s_check_interrupts_try,
    sift_f1s_cut_lock_try, sift_f1s_dir_free, sift_f1s_dir_read_try, sift_f1s_free_below_try,
    sift_f1s_free_profile_try, sift_f1s_free_stats_try, sift_f1s_imm_extents_try,
    sift_f1s_lane_extents_try, sift_f1s_lock_for_cut_try, sift_f1s_note_shrink_try,
    sift_f1s_online_fallback_possible, sift_f1s_orphan_sweep_try, sift_f1s_recycle_try,
    sift_f1s_rel_file_is_new, sift_f1s_rel_is_index, sift_f1s_rel_nblocks_try,
    sift_f1s_run_chain_step_try, sift_f1s_run_move_step_try, sift_f1s_run_shift_step_try,
    sift_f1s_run_shrink_step_try, sift_f1s_say_skipped, sift_f1s_skip_level,
    sift_f1s_space_test_point, sift_f1s_standby_streams, sift_f1s_store_tail_blocks_try,
    sift_f1s_store_truncate_try, sift_f1s_test_space_error_try, sift_f1s_unlock_rel,
    sift_store_space_exclusive,
};
pub(crate) use crate::maint_pg_ffi::vacuum::sift_vacuum_rewrite_cap;
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::space::{TRUNCATE_FRACTION, TRUNCATE_MIN_BLOCKS, space_worth};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;

use crate::f1::common::err_from_buf;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::store::relocate::RsShrinkLayout;
use crate::f1::store::shrink_layout::{
    sift_rs_f1_shrink_layout, sift_store_shrink_fits, sift_store_shrink_layout_free,
};
use crate::f1::store::types::CSiftExtent;
use crate::f1::store::types::CSiftSegEntry;

const SPACE_MIN_RUN: u32 = 16;
const SPACE_SMALL_RUN_FRACTION: i64 = 5;
pub(crate) const SPACE_ROUNDS: usize = 64;
pub(crate) const SPACE_QUANTUM: u64 = 16 << 20;
pub(crate) const SHRINK_SHARE: u64 = 4;
const SPACE_CHAIN_SPARE: u32 = 3;
use crate::f1::consts::SIFT_SHRINK_LOCK;
use crate::f1::consts::SIFT_TBL_SEG_TOMB;
pub(crate) use crate::f1::consts::SKIP_FALLBACK;
use crate::f1::consts::SKIP_LOCK;
use crate::f1::consts::SKIP_SNAPSHOT;
use crate::f1::consts::SKIP_STANDBY;
pub(crate) use crate::sys::csys::sql_api::SIFT_SHRINK_OPEN;

thread_local! {
    pub(crate) static CUT_NOWAIT: Cell<bool> = const { Cell::new(false) };
    static CUT_WHY: Cell<u16> = const { Cell::new(SIFT_SHRINK_OPEN) };
    pub(crate) static CUT_BUSY: Cell<bool> = const { Cell::new(false) };
    pub(crate) static CUT_BUSY_MS: Cell<i32> = const { Cell::new(0) };
    pub(crate) static CUT_FALLBACK: Cell<bool> = const { Cell::new(false) };
    pub(crate) static SPACE_COPIED: Cell<u64> = const { Cell::new(0) };
    pub(crate) static SPACE_RESUME: Cell<bool> = const { Cell::new(false) };
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CFreeStats {
    pub pages: i64,
    pub records: i64,
    pub blocks: i64,
    pub reusable: i64,
    pub largest: i64,
}

const _: () = assert!(core::mem::size_of::<CFreeStats>() == 40);

#[derive(Copy, Clone)]
struct SpaceSeg {
    generation: u64,
    blocks: u64,
    end: u32,
}

use crate::f1::store::freelist_ops::sift_store_cut_online;

#[inline]
unsafe fn sift_free_profile_below(fp: *const c_void, limit: u32) -> i64 {
    // SAFETY: caller upholds `sift_free_profile_below` pointer contract.
    unsafe { crate::f1::core::freelist_profile::sift_free_profile_below(fp.cast(), limit) }
}

#[inline]
unsafe fn sift_free_profile_free(fp: *mut c_void) {
    // SAFETY: caller upholds `sift_free_profile_free` pointer contract.
    unsafe { crate::f1::core::freelist_profile::sift_free_profile_free(fp.cast()) }
}

unsafe extern "C" {

    pub(crate) fn sift_xid_unassignable() -> bool;
}

use crate::abi::consts::EXCLUSIVE_LOCK;

#[inline]
pub(crate) fn worth(blocks: i64, nblocks: u32) -> bool {
    if blocks <= 0 {
        return false;
    }
    let b = blocks as u64;
    space_worth(b, nblocks) || b >= u64::from(nblocks / TRUNCATE_FRACTION)
}

#[inline]
fn cut_what(rel: *mut c_void) -> *const c_char {
    // SAFETY: inspects relation kind.
    if unsafe { sift_f1s_rel_is_index(rel) } {
        c"index".as_ptr()
    } else {
        c"table".as_ptr()
    }
}

pub(crate) fn online_cut_wanted(rel: *mut c_void) -> bool {
    // SAFETY: checks online fallback eligibility and standby streaming.
    unsafe {
        sift_f1s_online_fallback_possible(rel)
            && (CUT_FALLBACK.with(Cell::get) || sift_f1s_standby_streams())
    }
}

pub(crate) fn cut_skipped(
    rel: *mut c_void,
    what: *const c_char,
    elevel: i32,
    why: i32,
    blocks: i64,
    waited: i32,
    more: i64,
) {
    // SAFETY: formats and logs INFO/LOG message via PG `ereport`.
    let lvl = unsafe { sift_f1s_skip_level(elevel) };
    // SAFETY: reports skipped cut.
    let res = unsafe { sift_f1s_say_skipped(rel, what, lvl, why, blocks, waited, more) };
    CUT_WHY.with(|c| c.set(res));
}

pub(crate) fn rel_nblocks(rel: *mut c_void) -> Result<u32, SiftError> {
    let mut n = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: queries `RelationGetNumberOfBlocks`.
        unsafe { sift_f1s_rel_nblocks_try(rel, &mut n, eb) }
    })?;
    Ok(n)
}

pub(crate) fn free_stats(rel: *mut c_void) -> Result<CFreeStats, SiftError> {
    let mut fs = CFreeStats::default();
    crate::guard::host_try(|eb| {
        // SAFETY: queries `sift_store_free_stats`.
        unsafe { sift_f1s_free_stats_try(rel, &mut fs, eb) }
    })?;
    Ok(fs)
}

pub(crate) fn note_shrink(rel: *mut c_void, why: u16, shrunk: bool) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: updates metapage shrink status under SIFT_HOST_TRY.
        unsafe { sift_f1s_note_shrink_try(rel, why, shrunk, eb) }
    })?;
    Ok(())
}

pub(crate) fn lock_for_cut(
    rel: *mut c_void,
    what: *const c_char,
    elevel: i32,
) -> Result<i32, SiftError> {
    let mut mode = 0i32;
    let mut waited = 0i32;
    let mut standby = false;
    crate::guard::host_try(|eb| {
        // SAFETY: attempts conditional lock for truncation under SIFT_HOST_TRY.
        unsafe {
            sift_f1s_lock_for_cut_try(
                rel,
                CUT_NOWAIT.with(Cell::get),
                &mut mode,
                &mut waited,
                &mut standby,
                eb,
            )
        }
    })?;
    if standby {
        let fs = free_stats(rel)?;
        cut_skipped(rel, what, elevel, SKIP_STANDBY, fs.blocks, 0, 0);
        return Ok(0);
    }
    if mode == 0 {
        // SAFETY: checks online fallback eligibility.
        if unsafe { sift_f1s_online_fallback_possible(rel) } {
            CUT_BUSY.with(|c| c.set(true));
            CUT_BUSY_MS.with(|c| c.set(waited));
            CUT_WHY.with(|c| c.set(SIFT_SHRINK_LOCK));
        } else {
            let fs = free_stats(rel)?;
            cut_skipped(rel, what, elevel, SKIP_LOCK, fs.blocks, waited, 0);
        }
    }
    Ok(mode)
}

pub(crate) fn online_cut(index: *mut c_void, elevel: i32) -> Result<u32, SiftError> {
    CUT_WHY.with(|c| c.set(SIFT_SHRINK_OPEN));
    sift_store_cut_online(true);
    let res = (|| -> Result<u32, SiftError> {
        let mut tail = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: computes tail blocks under SIFT_HOST_TRY.
            unsafe { sift_f1s_store_tail_blocks_try(index, &mut tail, eb) }
        })?;
        let nb = rel_nblocks(index)?;
        if tail > 0 && (tail >= TRUNCATE_MIN_BLOCKS || tail >= nb / TRUNCATE_FRACTION) {
            let mut got = false;
            let mut waited = 0i32;
            crate::guard::host_try(|eb2| {
                // SAFETY: tries `ExclusiveLock` under SIFT_HOST_TRY.
                unsafe {
                    sift_f1s_cut_lock_try(
                        index,
                        EXCLUSIVE_LOCK,
                        CUT_NOWAIT.with(Cell::get),
                        &mut got,
                        &mut waited,
                        eb2,
                    )
                }
            })?;
            if got {
                let mut freed = 0u32;
                let mut eb3 = SiftErrBuf::zeroed();
                // SAFETY: truncates file under `ExclusiveLock`.
                let st3 = unsafe { sift_f1s_store_truncate_try(index, &mut freed, &mut eb3) };
                // SAFETY: always releases `ExclusiveLock`.
                unsafe { sift_f1s_unlock_rel(index, EXCLUSIVE_LOCK) };
                if st3 != SiftStatus::Ok {
                    return Err(err_from_buf(st3, &eb3));
                }
                return Ok(freed);
            }
            let fs = free_stats(index)?;
            cut_skipped(
                index,
                c"index".as_ptr(),
                elevel,
                SKIP_LOCK,
                fs.blocks,
                waited,
                0,
            );
            Ok(0)
        } else {
            let fs = free_stats(index)?;
            if worth(fs.blocks - fs.reusable, nb) {
                cut_skipped(
                    index,
                    c"index".as_ptr(),
                    elevel,
                    SKIP_SNAPSHOT,
                    fs.blocks - fs.reusable,
                    0,
                    0,
                );
            }
            Ok(0)
        }
    })();
    sift_store_cut_online(false);
    let freed = res?;
    note_shrink(index, CUT_WHY.with(Cell::get), freed > 0)?;
    if freed > 0 {
        // SAFETY: logs truncation line.
        unsafe { sift_cut_say_truncated(index, c"index".as_ptr(), elevel, freed, true) };
    }
    Ok(freed)
}

pub(crate) fn seg_extents(
    rel: *mut c_void,
    e: &CSiftSegEntry,
) -> Result<(Vec<CSiftExtent>, *mut CSiftExtent, i32), SiftError> {
    let mut ext_p: *mut CSiftExtent = ptr::null_mut();
    let mut n = 0i32;
    let mut eb = SiftErrBuf::zeroed();
    let st = if e.kind == SiftSegKind::Immutable as u8 {
        // SAFETY: reads immutable segment extents under SIFT_HOST_TRY.
        unsafe { sift_f1s_imm_extents_try(rel, e, &mut ext_p, &mut n, &mut eb) }
    } else {
        // SAFETY: reads lane segment extents under SIFT_HOST_TRY.
        unsafe { sift_f1s_lane_extents_try(rel, e, &mut ext_p, &mut n, &mut eb) }
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let v = if n > 0 && !ext_p.is_null() {
        // SAFETY: `ext_p` holds `n` entries.
        unsafe { slice::from_raw_parts(ext_p, n as usize) }.to_vec()
    } else {
        Vec::new()
    };
    Ok((v, ext_p, n))
}

fn space_segments(rel: *mut c_void, segs: &[CSiftSegEntry]) -> Result<Vec<SpaceSeg>, SiftError> {
    let mut out = Vec::with_capacity(segs.len());
    for s in segs {
        let (ext, raw, _) = seg_extents(rel, s)?;
        // SAFETY: frees PG extent array.
        unsafe { crate::f1::common::pg_free(raw.cast::<c_void>()) };
        let blocks: u64 = ext.iter().map(|e| u64::from(e.nblocks)).sum();
        let end = ext.iter().map(|e| e.start + e.nblocks).max().unwrap_or(0);
        out.push(SpaceSeg {
            generation: s.generation,
            blocks,
            end,
        });
    }
    out.sort_unstable_by_key(|b| core::cmp::Reverse(b.end));
    Ok(out)
}

fn space_plan_pass(
    rel: *mut c_void,
    hwm: u32,
    budget: u64,
    segs: &[SpaceSeg],
    min_run: u32,
) -> Result<(usize, i64, u32), SiftError> {
    let mut fp: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: builds free profile under SIFT_HOST_TRY.
        unsafe { sift_f1s_free_profile_try(rel, min_run, &mut fp, eb) }
    })?;
    let top = segs.first().map_or(0, |s| s.end);
    let mut best = 0usize;
    let mut step = 0usize;
    let mut moved = 0u64;
    let mut gain = 0i64;
    let mut all = 0i64;
    let mut limit = 0u32;
    let mut step_limit = 0u32;
    for j in 1..=segs.len() {
        let mut end = if j < segs.len() { segs[j].end } else { 0 };
        moved += segs[j - 1].blocks;
        // SAFETY: queries profile below `hwm`.
        if unsafe { sift_free_profile_below(fp, hwm) } < moved as i64 {
            break;
        }
        let mut lo = 0u32;
        let mut hi = hwm;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            // SAFETY: queries profile below `mid`.
            if unsafe { sift_free_profile_below(fp, mid) } < moved as i64 {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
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
    // SAFETY: frees free profile.
    unsafe { sift_free_profile_free(fp) };
    if worth(gain, hwm) {
        return Ok((best, gain, limit));
    }
    if step > 0 && worth(all, hwm) && step_limit < top {
        return Ok((step, gain, step_limit));
    }
    Ok((0, gain, limit))
}

pub(crate) fn shrink_fit(l: *const RsShrinkLayout, hwm: u32) -> u32 {
    let mut lo = 0u32;
    let mut hi = hwm;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `l` is valid.
        if !unsafe { sift_store_shrink_fits(l, mid, SPACE_CHAIN_SPARE) } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

pub(crate) fn shrink_keep(
    rel: *mut c_void,
    snap: *const c_void,
    hwm: u32,
) -> Result<u32, SiftError> {
    let mut l: *mut RsShrinkLayout = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: builds shrink layout.
        unsafe { sift_rs_f1_shrink_layout(rel, snap, &mut l, eb) }
    })?;
    let keep = shrink_fit(l, hwm);
    // SAFETY: frees shrink layout.
    unsafe { sift_store_shrink_layout_free(l) };
    Ok(if worth(i64::from(hwm) - i64::from(keep), hwm) {
        keep
    } else {
        hwm
    })
}

pub(crate) fn shrink_chain(rel: *mut c_void, chain: &[u32], keep: u32) -> Result<u64, SiftError> {
    let above = chain.iter().filter(|&&b| b >= keep).count() as u64;
    if above == 0 {
        return Ok(0);
    }
    let mut done = false;
    let mut deferred = false;
    crate::guard::host_try(|eb| {
        // SAFETY: runs chain rewrite step under SIFT_HOST_TRY.
        unsafe { sift_f1s_run_chain_step_try(rel, keep, &mut done, &mut deferred, eb) }
    })?;
    Ok(if done && !deferred {
        above * (SIFT_BLCKSZ as u64)
    } else {
        0
    })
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
            // SAFETY: frees directory snapshot allocated by `sift_f1s_dir_read_try`.
            unsafe { sift_f1s_dir_free(self.snap) };
        }
    }
}

pub(crate) fn dir_read_snap(rel: *mut c_void) -> Result<DirSnapGuard, SiftError> {
    let mut snap: *mut c_void = ptr::null_mut();
    let mut hwm = 0u32;
    let mut backoff = false;
    let mut sp: *const CSiftSegEntry = ptr::null();
    let mut ns = 0i32;
    let mut cp: *const u32 = ptr::null();
    let mut nc = 0i32;
    crate::guard::host_try(|eb| {
        // SAFETY: reads directory snapshot under SIFT_HOST_TRY.
        unsafe {
            sift_f1s_dir_read_try(
                rel,
                &mut snap,
                &mut hwm,
                &mut backoff,
                &mut sp,
                &mut ns,
                &mut cp,
                &mut nc,
                eb,
            )
        }
    })?;
    // SAFETY: `sp` holds `ns` entries while `snap` lives.
    let segs = unsafe { crate::guard::opt_slice(sp, ns.max(0) as usize) }.to_vec();
    // SAFETY: `cp` holds `nc` block numbers while `snap` lives.
    let chain = unsafe { crate::guard::opt_slice(cp, nc.max(0) as usize) }.to_vec();
    Ok(DirSnapGuard {
        snap,
        hwm,
        backoff,
        segs,
        chain,
    })
}

fn space_relocate(
    rel: *mut c_void,
    mut budget: u64,
    relocate_page: *const c_void,
) -> Result<(), SiftError> {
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
            let mut fb = 0i64;
            crate::guard::host_try(|eb2| {
                // SAFETY: checks free blocks below `ssegs[0].end`.
                unsafe { sift_f1s_free_below_try(rel, ssegs[0].end, 1, &mut fb, eb2) }
            })?;
            if fb * SPACE_SMALL_RUN_FRACTION >= i64::from(ssegs[0].end) {
                let (n2, _, lim2) = space_plan_pass(rel, hwm, budget, &ssegs, 1)?;
                n = n2;
                limit = lim2;
            }
        }
        if n == 0 {
            // Try shift round on the highest immutable segment.
            let Some(top_s) = ssegs.first() else { break };
            let Some(e) = segs_vec.iter().find(|x| x.generation == top_s.generation) else {
                break;
            };
            if e.kind != SiftSegKind::Immutable as u8 {
                break;
            }
            if !SPACE_RESUME.with(Cell::get) && SPACE_COPIED.with(Cell::get) == 0 {
                let mut fb = 0i64;
                crate::guard::host_try(|eb2| {
                    // SAFETY: checks free blocks below `top_s.end`.
                    unsafe { sift_f1s_free_below_try(rel, top_s.end, SPACE_MIN_RUN, &mut fb, eb2) }
                })?;
                if !worth(fb, hwm) {
                    let min_run = (top_s.blocks.min(u64::from(SPACE_MIN_RUN)) as u32).max(1);
                    if min_run >= SPACE_MIN_RUN {
                        break;
                    }
                    let mut fb2 = 0i64;
                    crate::guard::host_try(|eb3| {
                        // SAFETY: checks smaller free runs below `top_s.end`.
                        unsafe { sift_f1s_free_below_try(rel, top_s.end, min_run, &mut fb2, eb3) }
                    })?;
                    if fb2 * SPACE_SMALL_RUN_FRACTION < i64::from(top_s.end) {
                        break;
                    }
                }
            }
            let mut done = false;
            let mut written = 0u64;
            crate::guard::host_try(|eb4| {
                // SAFETY: executes shift step under SIFT_HOST_TRY.
                unsafe { sift_f1s_run_shift_step_try(rel, e, budget, &mut done, &mut written, eb4) }
            })?;
            if !done || written == 0 {
                break;
            }
            budget = budget.saturating_sub(written);
            SPACE_COPIED.with(|c| c.set(c.get() + written));
            // SAFETY: test crash point 4.
            unsafe { sift_f1s_space_test_point(4) };
            continue;
        }
        for target in ssegs.iter().take(n) {
            let dir2 = dir_read_snap(rel)?;
            let e_opt = dir2
                .segs
                .iter()
                .find(|x| x.generation == target.generation)
                .copied();
            drop(dir2);
            let Some(e) = e_opt else { continue };
            let (_ext_v, raw_ext, nrel) = seg_extents(rel, &e)?;
            let mut done = false;
            let mut written = 0u64;
            let mut new_hdr = 0u32;
            let mut eb3 = SiftErrBuf::zeroed();
            // SAFETY: executes relocation move step under SIFT_HOST_TRY.
            let st3 = unsafe {
                sift_f1s_run_move_step_try(
                    rel,
                    &e,
                    raw_ext,
                    nrel,
                    limit,
                    budget,
                    relocate_page,
                    &mut done,
                    &mut written,
                    &mut new_hdr,
                    &mut eb3,
                )
            };
            // SAFETY: frees PG extent array.
            unsafe { crate::f1::common::pg_free(raw_ext.cast::<c_void>()) };
            if st3 != SiftStatus::Ok {
                return Err(err_from_buf(st3, &eb3));
            }
            if !done || written == 0 {
                return Ok(());
            }
            if e.kind == SiftSegKind::WbufOpen as u8 && (e.flags & SIFT_TBL_SEG_TOMB) == 0 {
                crate::guard::host_try(|eb4| {
                    // SAFETY: checks `sift_test_space_error` fault injection under SIFT_HOST_TRY.
                    unsafe { sift_f1s_test_space_error_try(e.header_blk, new_hdr, eb4) }
                })?;
            }
            // SAFETY: test crash point 2.
            unsafe { sift_f1s_space_test_point(2) };
            budget = budget.saturating_sub(written);
            SPACE_COPIED.with(|c| c.set(c.get() + written));
            crate::guard::host_try(|eb5| {
                // SAFETY: checks interrupts under SIFT_HOST_TRY.
                unsafe { sift_f1s_check_interrupts_try(eb5) }
            })?;
        }
    }
    Ok(())
}

fn space_chain(rel: *mut c_void) -> Result<u64, SiftError> {
    let dir = dir_read_snap(rel)?;
    let (hwm, segs_vec, chain_vec) = (dir.hwm, dir.segs.clone(), dir.chain.clone());
    drop(dir);
    let mut lo = if !chain_vec.is_empty() {
        let ssegs = space_segments(rel, &segs_vec)?;
        ssegs.first().map_or(0, |s| s.end)
    } else {
        0
    };
    let mut hi = if !chain_vec.is_empty() { hwm } else { 0 };
    let mut fp: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb2| {
        // SAFETY: builds free profile with min_run=1.
        unsafe { sift_f1s_free_profile_try(rel, 1, &mut fp, eb2) }
    })?;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let above = chain_vec.iter().filter(|&&b| b >= mid).count();
        let need = if above > 0 {
            (above * 2 + SPACE_CHAIN_SPARE as usize).min(chain_vec.len() + 1) as i64
        } else {
            0
        };
        // SAFETY: queries profile below `mid`.
        if unsafe { sift_free_profile_below(fp, mid) } < need {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    // SAFETY: frees profile.
    unsafe { sift_free_profile_free(fp) };
    shrink_chain(rel, &chain_vec, lo)
}

pub(crate) fn cut_locked(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: i32,
    budget: u64,
) -> Result<u32, SiftError> {
    CUT_WHY.with(|c| c.set(SIFT_SHRINK_OPEN));
    let what = cut_what(rel);
    let held = lock_for_cut(rel, what, elevel)?;
    if held == 0 {
        note_shrink(rel, CUT_WHY.with(Cell::get), false)?;
        return Ok(0);
    }
    // SAFETY: enables space_exclusive under exclusive relation lock.
    unsafe { sift_store_space_exclusive(rel, true) };
    let res = (|| -> Result<u32, SiftError> {
        if budget > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: recycles freelist under SIFT_HOST_TRY.
                unsafe { sift_f1s_recycle_try(rel, eb) }
            })?;
            // SAFETY: test crash point 1.
            unsafe { sift_f1s_space_test_point(1) };
            space_relocate(rel, budget, relocate_page)?;
            let cmoved = space_chain(rel)?;
            SPACE_COPIED.with(|c| c.set(c.get() + cmoved));
        }
        let mut freed = 0u32;
        crate::guard::host_try(|eb2| {
            // SAFETY: truncates file tail under SIFT_HOST_TRY.
            unsafe { sift_f1s_store_truncate_try(rel, &mut freed, eb2) }
        })?;
        Ok(freed)
    })();
    // SAFETY: always clears space_exclusive and unlocks relation.
    unsafe {
        sift_store_space_exclusive(rel, false);
        sift_f1s_unlock_rel(rel, held);
    }
    let freed = res?;
    note_shrink(rel, SIFT_SHRINK_OPEN, freed > 0)?;
    if freed > 0 {
        // SAFETY: logs truncation line.
        unsafe { sift_cut_say_truncated(rel, what, elevel, freed, false) };
    }
    Ok(freed)
}

pub(crate) fn space_budget_rs(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: i32,
    mut budget: u64,
) -> Result<u32, SiftError> {
    // SAFETY: checks whether XID can be assigned.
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
    let mut tail = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: computes tail blocks under SIFT_HOST_TRY.
        unsafe { sift_f1s_store_tail_blocks_try(rel, &mut tail, eb) }
    })?;
    let fs = free_stats(rel)?;
    if !worth(i64::from(tail), nblocks)
        && !(budget > 0 && (SPACE_RESUME.with(Cell::get) || worth(fs.blocks, nblocks)))
    {
        note_shrink(rel, SIFT_SHRINK_OPEN, false)?;
        return Ok(0);
    }
    cut_locked(rel, relocate_page, elevel, budget)
}
