//! Gives the slabs of metadata pages back: empty ones, unused ends, and pages that keep sparse ones alive.

use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::alloc::push_free_run;
use crate::f2::manifest::fsm::check::{reader, stats_fast};
use crate::f2::manifest::fsm::rehome_coalesce::meta_move_active;
use crate::f2::manifest::fsm::rt::{FsmCtx, read_root, set_chain_flag, set_high_water};
use crate::f2::manifest::fsm::rt_chain::read_chain_page;
use crate::f2::manifest::fsm::slab_sweep::{
    locator, online_reclaim_found_nothing, rehome_sparse, with_online_reclaim_neg,
};
use crate::f2::manifest::fsm::test_limit;
use crate::f2::manifest::pg_io::{SIFT_FSM_BLKNO, pg_check_interrupts, sift_f2_pg_point};
use crate::f2::manifest::rel_handle;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::slab::{SlabDirectory, meta_reserve};
use sift_f2_fsm::slab_ops::{
    apply_empty_victim_on_pages, apply_host_move_on_pages, apply_suffix_victim_on_pages, patch_plan_prev_after_unlink,
    plan_online_reclaim_coalesced, validate_host_move_target,
};
use sift_f2_fsm::slab_reclaim::{
    EmptySlabVictim, HostMovePlan, SuffixTrimVictim, plan_empty_slabs, plan_host_move, plan_suffix_trims,
};
use sift_f2_fsm::wire::{SIFT_FSM_KEEP_SLABS, SIFT_TAIL_SHRINK_MIN_BLOCKS};
use sift_host::{BlockNo, SiftError};
const SIFT_FSM_RECYCLE_PLAN_MAX: u32 = 64;
const SIFT_FSM_SUFFIX_PLAN_MAX: u32 = 32;
const SIFT_FSM_SPARSE_SCAN_MAX: i64 = 64;
const SIFT_FSM_LARGE_META_FREE: u64 = 1024;
const SIFT_FSM_SPARSE_PAGES: u32 = 8;
const SIFT_FSM_SPARSE_PAGES_LARGE: u32 = 64;
const SIFT_FSM_SPARSE_SCAN_LARGE: i64 = 512;

/// Atomic-backed C-ABI mirror of `SiftFsmRecycleCounters` (`src/core/f2/meta.h`, 40 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicFsmRecycleCounters {
    pub slabs_recycled: AtomicU64,
    pub suffix_blocks_recycled: AtomicU64,
    pub pages_recycled: AtomicU64,
    pub sparse_pages_rehomed: AtomicU64,
    pub dir_scans: AtomicU64,
}
#[unsafe(no_mangle)]
pub static sift_fsm_recycle_counters: CAtomicFsmRecycleCounters = CAtomicFsmRecycleCounters {
    slabs_recycled: AtomicU64::new(0),
    suffix_blocks_recycled: AtomicU64::new(0),
    pages_recycled: AtomicU64::new(0),
    sparse_pages_rehomed: AtomicU64::new(0),
    dir_scans: AtomicU64::new(0),
};

fn count(counter: &AtomicU64, n: u32) {
    counter.fetch_add(u64::from(n), Ordering::Relaxed);
}

/// Takes the chain page of a slab into the change. The root is part of it already.
fn change_owner(rel: &HostRel, x: &mut PgXlog<'_>, owner: BlockNo) -> Result<Option<PageSlot>, SiftError> {
    let owner = owner.as_u32();
    if owner == SIFT_FSM_BLKNO {
        return Ok(None);
    }
    x.register(read_chain_page(rel, owner, Lock::Exclusive)?).map(Some)
}

/// Frees a slab without used pages. `None` ends the plan: the slab changed meanwhile.
fn finish_slab_change(mut x: PgXlog<'_>, at_end: bool, new_hw: u32) -> Result<(), SiftError> {
    if at_end {
        set_high_water(&mut x, new_hw)?;
    }
    x.finish()
}

fn drop_empty_slab(c: &mut FsmCtx<'_>, v: &EmptySlabVictim, truncating: bool) -> Result<Option<u32>, SiftError> {
    pg_check_interrupts()?;
    let (rel, high_water) = (c.rel, c.high_water()?);
    let mut x = c.change()?;
    x.register_kept()?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    let on_chain = v.owner_blk.as_u32() != SIFT_FSM_BLKNO;
    let mut host = None;
    let dropped = if v.lone_host && on_chain {
        let lone = host.insert(read_chain_page(rel, v.owner_blk.as_u32(), Lock::Exclusive)?);
        let mut lone = lone.page().clone();
        match change_owner(rel, &mut x, v.prev_blk)? {
            Some(prev) => {
                let [root, prev] = x.pages_mut([root, prev])?;
                apply_empty_victim_on_pages(root, Some(&mut lone), Some(prev), v, high_water, truncating)?
            }
            None => {
                let root = x.page_mut(root);
                apply_empty_victim_on_pages(root, Some(&mut lone), None, v, high_water, truncating)?
            }
        }
    } else if let Some(owner) = change_owner(rel, &mut x, v.owner_blk)? {
        let [root, owner] = x.pages_mut([root, owner])?;
        apply_empty_victim_on_pages(root, Some(owner), None, v, high_water, truncating)?
    } else {
        apply_empty_victim_on_pages(x.page_mut(root), None, None, v, high_water, truncating)?
    };
    if !dropped.accepted {
        return Ok(None);
    }
    if dropped.clear_chain_flag {
        set_chain_flag(&mut x, false)?;
    }
    drop(host);
    finish_slab_change(x, dropped.at_end, dropped.new_hw)?;
    sift_f2_pg_point(c"sift-fsm-recycle-after-unlink")?;
    if !dropped.at_end {
        push_free_run(c, v.start.as_u32(), v.nblocks)?;
    }
    Ok(Some(dropped.nblocks))
}

/// Moves a chain page into a lower slab of its table, so that its own slab becomes empty.
fn move_chain_page(c: &mut FsmCtx<'_>, plan: &HostMovePlan) -> Result<bool, SiftError> {
    let rel = c.rel;
    let mut x = c.change()?;
    x.register_kept()?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    let owner = read_chain_page(rel, plan.owner_blk.as_u32(), Lock::Exclusive)?;
    let Some((index, blk)) = validate_host_move_target(owner.page(), plan)? else {
        return Ok(false);
    };
    let prev = change_owner(rel, &mut x, plan.prev_blk)?;
    let new = x.register_new(PgBuf::new_blk(rel, blk.as_u32())?)?;
    let moved = if let Some(prev) = prev {
        let [root, prev, new] = x.pages_mut([root, prev, new])?;
        apply_host_move_on_pages(root, owner.page(), Some(prev), new, plan, index, blk)?
    } else {
        let [root, new] = x.pages_mut([root, new])?;
        apply_host_move_on_pages(root, owner.page(), None, new, plan, index, blk)?
    };
    if moved {
        x.finish()?;
    }
    Ok(moved)
}

/// Frees the unused end of a slab, and returns its blocks.
fn trim_slab(c: &mut FsmCtx<'_>, v: &SuffixTrimVictim) -> Result<u32, SiftError> {
    pg_check_interrupts()?;
    let (rel, high_water) = (c.rel, c.high_water()?);
    let mut x = c.change()?;
    x.register_kept()?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    let trimmed = if let Some(owner) = change_owner(rel, &mut x, v.owner_blk)? {
        let [root, owner] = x.pages_mut([root, owner])?;
        apply_suffix_victim_on_pages(root, Some(owner), v, high_water)?
    } else {
        apply_suffix_victim_on_pages(x.page_mut(root), None, v, high_water)?
    };
    if !trimmed.accepted {
        return Ok(0);
    }
    finish_slab_change(x, trimmed.at_end, trimmed.new_hw)?;
    if !trimmed.at_end {
        push_free_run(c, trimmed.trim_start, trimmed.trim_nblocks)?;
    }
    Ok(trimmed.trim_nblocks)
}

fn slab_dir(rel: &HostRel, root: &FsmRootPage, high_water: u32) -> Result<SlabDirectory, SiftError> {
    SlabDirectory::load(&CAbiHost, rel_handle(rel), root, high_water.max(16) as usize)
}

fn relocate_empty_chain_host(c: &mut FsmCtx<'_>) -> Result<bool, SiftError> {
    let root = reader(c.rel).read_root()?;
    if root.chain == 0 {
        return Ok(false);
    }
    match plan_host_move(&slab_dir(c.rel, &root, c.high_water()?)?, &root) {
        Some(plan) => move_chain_page(c, &plan),
        None => Ok(false),
    }
}

/// Frees the planned slabs. Returns the blocks, and whether the plan ended early.
fn drop_empty_slabs(
    c: &mut FsmCtx<'_>,
    plan: &mut [EmptySlabVictim],
    truncating: bool,
) -> Result<(u32, bool), SiftError> {
    let mut returned = 0u32;
    for at in 0..plan.len() {
        let Some(got) = drop_empty_slab(c, &plan[at], truncating)? else {
            return Ok((returned, true));
        };
        count(&sift_fsm_recycle_counters.slabs_recycled, 1);
        count(&sift_fsm_recycle_counters.pages_recycled, got);
        returned = returned.wrapping_add(got);
        if plan[at].lone_host {
            patch_plan_prev_after_unlink(plan, at);
        }
    }
    Ok((returned, false))
}

fn trim_slabs(c: &mut FsmCtx<'_>, plan: &[SuffixTrimVictim]) -> Result<u32, SiftError> {
    let mut returned = 0u32;
    for victim in plan {
        let got = trim_slab(c, victim)?;
        count(&sift_fsm_recycle_counters.suffix_blocks_recycled, got);
        count(&sift_fsm_recycle_counters.pages_recycled, got);
        returned = returned.wrapping_add(got);
    }
    Ok(returned)
}

/// Frees up to `limit` slabs without used pages, and returns their blocks.
pub(crate) fn recycle_slabs_batch(c: &mut FsmCtx<'_>, limit: u32, truncating: bool) -> Result<u32, SiftError> {
    let (mut returned, mut left) = (0u32, limit);
    while left > 0 {
        let cap = left.min(SIFT_FSM_RECYCLE_PLAN_MAX);
        let root = reader(c.rel).read_root()?;
        let mut plan = Vec::new();
        if root.chain != 0 || root.slabs.len() as u32 > SIFT_FSM_KEEP_SLABS {
            let high_water = c.high_water()?;
            let dir = slab_dir(c.rel, &root, high_water)?;
            plan = plan_empty_slabs(&dir, &root, BlockNo::new(high_water), truncating, cap as usize);
            count(&sift_fsm_recycle_counters.dir_scans, 1);
        }
        let planned = plan.len() as u32;
        let (got, stopped) = drop_empty_slabs(c, &mut plan, truncating)?;
        returned = returned.wrapping_add(got);
        left -= planned;
        if stopped {
            break;
        }
        if planned == cap {
            continue;
        }
        if root.chain == 0 || left == 0 || !relocate_empty_chain_host(c)? {
            break;
        }
        left -= 1;
    }
    Ok(returned)
}

/// Frees the unused ends of up to `limit` slabs, and returns their blocks.
fn trim_slab_suffixes(c: &mut FsmCtx<'_>, limit: u32) -> Result<u32, SiftError> {
    let (mut returned, mut left) = (0u32, limit);
    while left > 0 {
        let cap = left.min(SIFT_FSM_SUFFIX_PLAN_MAX);
        let root = reader(c.rel).read_root()?;
        let (slabs, free) = (root.slabs.len() as u32, u64::from(root.meta.meta_free_count));
        if (root.chain == 0 && slabs <= 1) || free < u64::from(meta_reserve(slabs)) + SIFT_TAIL_SHRINK_MIN_BLOCKS {
            break;
        }
        let high_water = c.high_water()?;
        let dir = slab_dir(c.rel, &root, high_water)?;
        let plan = plan_suffix_trims(&dir, &root, BlockNo::new(high_water), cap as usize);
        count(&sift_fsm_recycle_counters.dir_scans, 1);
        let got = trim_slabs(c, &plan)?;
        returned = returned.wrapping_add(got);
        left -= plan.len() as u32;
        if got == 0 || (plan.len() as u32) < cap {
            break;
        }
    }
    Ok(returned)
}

pub(crate) fn recycle_and_trim_slabs(c: &mut FsmCtx<'_>, limit: u32) -> Result<u32, SiftError> {
    if c.keep_empty || meta_move_active(c.rel) {
        return Ok(0);
    }
    c.make_exclusive()?;
    let dropped = recycle_slabs_batch(c, limit, false)?;
    Ok(dropped.wrapping_add(trim_slab_suffixes(c, limit)?))
}

/// Gives slabs back while others use the relation, and returns the freed blocks.
pub(crate) fn reclaim_online_slabs(c: &mut FsmCtx<'_>, limit: u32) -> Result<u32, SiftError> {
    if c.keep_empty || meta_move_active(c.rel) {
        return Ok(0);
    }
    c.make_exclusive()?;
    let (rel, high_water) = (c.rel, c.high_water()?);
    let (empty_cap, suffix_cap) = (limit.min(SIFT_FSM_RECYCLE_PLAN_MAX), limit.min(SIFT_FSM_SUFFIX_PLAN_MAX));
    let root = reader(rel).read_root()?;
    let clean = with_online_reclaim_neg(Clone::clone);
    let (host, handle, loc) = (&CAbiHost, rel_handle(rel), locator(rel));
    let (empty, suffix) = (empty_cap as usize, suffix_cap as usize);
    let mut plan = plan_online_reclaim_coalesced(host, handle, &root, loc, high_water, empty, suffix, &clean)?;
    if !plan.scanned {
        return Ok(0);
    }
    count(&sift_fsm_recycle_counters.dir_scans, 1);
    let mut freed = 0u32;
    if !plan.empty.is_empty() {
        let planned = plan.empty.len() as u32;
        let (got, stopped) = drop_empty_slabs(c, &mut plan.empty, false)?;
        freed = got;
        if stopped {
            return Ok(freed);
        }
        if planned == empty_cap && limit > empty_cap {
            freed = freed.wrapping_add(recycle_slabs_batch(c, limit - empty_cap, false)?);
        } else if planned < empty_cap && limit > planned && relocate_empty_chain_host(c)? {
            freed = freed.wrapping_add(recycle_slabs_batch(c, limit - planned - 1, false)?);
        }
        freed = freed.wrapping_add(trim_slab_suffixes(c, limit)?);
    } else if !plan.suffix.is_empty() {
        freed = trim_slabs(c, &plan.suffix)?;
        if plan.suffix.len() as u32 == suffix_cap && limit > suffix_cap && freed > 0 {
            freed = freed.wrapping_add(trim_slab_suffixes(c, limit - suffix_cap)?);
        }
    }
    let changed = !plan.empty.is_empty() || freed > 0;
    let meta_free = if changed { stats_fast(rel)?.meta_free } else { u64::from(root.meta.meta_free_count) };
    let large = meta_free > SIFT_FSM_LARGE_META_FREE;
    if changed && !large {
        return Ok(freed);
    }
    let (pages, scan) = if large {
        (SIFT_FSM_SPARSE_PAGES_LARGE, SIFT_FSM_SPARSE_SCAN_LARGE)
    } else {
        (SIFT_FSM_SPARSE_PAGES, SIFT_FSM_SPARSE_SCAN_MAX)
    };
    let scan = test_limit(c"fsm_sparse_scan", scan) as u32;
    let (moved, scanned, parked) = rehome_sparse(c, pages, scan, (!changed).then_some(plan.sparse_floor))?;
    count(&sift_fsm_recycle_counters.dir_scans, u32::from(scanned));
    count(&sift_fsm_recycle_counters.sparse_pages_rehomed, moved);
    if moved > 0 {
        return Ok(freed.wrapping_add(recycle_and_trim_slabs(c, limit)?));
    }
    if !changed && plan.root_lsn != 0 && (plan.sparse_floor.is_none() || parked) {
        online_reclaim_found_nothing(locator(rel), plan.root_lsn, high_water);
    }
    Ok(freed)
}
