use crate::f2::manifest::edit::PgBuf;
use crate::f2::manifest::fsm::alloc::{
    alloc_meta_page, check_release_owner, grow_meta, release_room, struct_release_room,
};
use crate::f2::manifest::fsm::check::{
    sift_rs_fsm_check, sift_rs_fsm_quarantine_backpressure_eval, sift_rs_fsm_rehome_cut,
};
use crate::f2::manifest::fsm::lease;
use crate::f2::manifest::fsm::rehome_coalesce::meta_move_active;
use crate::f2::manifest::fsm::release_guard::release_guard;
use crate::f2::manifest::fsm::rt::FsmCtx;
use crate::f2::manifest::fsm::rt_lists::{push_run_in, slab_contains, slab_put_run};
use crate::f2::manifest::fsm::rt_reclaim::{queue_new_head, reclaim_locked, reclaim_maintenance, release_mvcc_in};
use crate::f2::manifest::fsm::rt_slab::{alloc_meta_batch, free_meta_batch};
use crate::f2::manifest::fsm::rt_struct::{prepare_struct_tail, reclaim_struct_batch};
use crate::f2::manifest::fsm::rt_sweep::{note_orphans, swept_clean_forget, track_alloc};
use crate::f2::manifest::fsm::slab_sweep::{
    chain_memo_forget, locator, meta_pool_forget, meta_pool_set_dry, meta_pool_should_refill,
};
use crate::f2::manifest::fsm::tree::peek_root;
use crate::f2::manifest::pg_io::{
    pg_call_res, pg_check_interrupts, rel_nblocks, sift_f2_pg_horizon, sift_f2_pg_maint_request,
    sift_f2_pg_phase_visit, sift_f2_pg_point, sift_f2_pg_rel_is_derived, sift_f2_pg_standby_conflicts,
    sift_f2_pg_standby_safe_horizon, sift_f2_pg_standby_streams, sift_f2_pg_top_fxid,
};
use crate::f2::manifest::{CSiftExtent, CSiftFsmStats};
use crate::f2::storage::part::preferred::sift_part_discard_preferred;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_f2_fsm::wire::{SIFT_FSM_PAGE_CAP, SIFT_FSM_POOL_SPAN, SIFT_FSM_QUEUE_CAP, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::xact::hold_interrupts;
const META_POOL_RETRY_EVERY: u32 = 8;
const SIFT_FSM_PIN_MIN_BLOCKS: u64 = 32;

pub unsafe fn sift_fsm_rehome_cut(rel: &HostRel, top: u32, end: u32) -> u32 {
    pg_call_res(rel.as_ptr(), || {
        sift_f2_pg_phase_visit(11);
        sift_rs_fsm_rehome_cut(rel, top, end)
    })
}

pub unsafe extern "C" fn sift_fsm_check(rel: &HostRel) -> CSiftFsmStats {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_check(rel))
}

/// Forgets what this backend remembers about the allocator of a relation.
pub fn sift_fsm_cache_discard_rel(rel: &HostRel) {
    let file = rel.locator();
    // SAFETY: the locator is a value of this function.
    unsafe { sift_part_discard_preferred(&file) };
    chain_memo_forget(locator(rel));
    swept_clean_forget(rel);
    meta_pool_forget(locator(rel));
}

fn quarantine_backpressure(rel: &HostRel, min_blocks: u64, extra_blocks: u64) -> Result<bool, SiftError> {
    reclaim_maintenance(rel)?;
    let own = sift_f2_pg_top_fxid();
    let target = if own != 0 { own } else { xact::next_full_xid() };
    let horizon = sift_f2_pg_horizon(rel)?;
    let pinned =
        (horizon.oldest != 0 && horizon.oldest < target) || horizon.vacuum_reading || sift_f2_pg_standby_streams();
    sift_rs_fsm_quarantine_backpressure_eval(rel, rel_nblocks(rel)?, min_blocks, extra_blocks, pinned)
}

pub fn sift_fsm_quarantine_backpressure_min(rel: &HostRel, min_blocks: u64) -> bool {
    pg_call_res(rel.as_ptr(), || quarantine_backpressure(rel, min_blocks, 0))
}

/// Whether the freed blocks that nobody can reuse yet, with `extra_blocks` more, are too many.
pub fn under_backpressure(rel: &HostRel, extra_blocks: u64) -> Result<bool, SiftError> {
    quarantine_backpressure(rel, SIFT_FSM_PIN_MIN_BLOCKS, extra_blocks)
}

pub fn sift_fsm_quarantine_backpressure(rel: &HostRel) -> bool {
    pg_call_res(rel.as_ptr(), || under_backpressure(rel, 0))
}

/// A run for each block.
pub(crate) fn single_blocks(blocks: &[u32]) -> Vec<CSiftExtent> {
    blocks.iter().map(|&start| CSiftExtent { start, nblocks: 1 }).collect()
}

/// Frees runs that no reader ever saw. After an error `runs` holds what is still to free.
pub(crate) fn release_unpublished(rel: &HostRel, runs: &mut Vec<CSiftExtent>) -> Result<(), SiftError> {
    if runs.is_empty() {
        return Ok(());
    }
    let mut c = FsmCtx::open(rel)?;
    check_release_owner(rel, runs)?;
    while !runs.is_empty() {
        pg_check_interrupts()?;
        if !release_unpublished_batch(&mut c, runs)? {
            grow_meta(&mut c)?;
            if !release_unpublished_batch(&mut c, runs)? {
                return Err(SiftError::corrupt_index(
                    "The allocator could not return an unpublished run after growing its reserve.",
                ));
            }
        }
        if !runs.is_empty() {
            sift_f2_pg_point(c"sift-fsm-release-unpublished-batch")?;
        }
    }
    Ok(())
}

/// Frees the last runs in one change. Returns false when the change had no room for any block.
fn release_unpublished_batch(c: &mut FsmCtx<'_>, runs: &mut Vec<CSiftExtent>) -> Result<bool, SiftError> {
    let rel = c.rel;
    let (mut x, root) = c.change_root()?;
    let (mut left, mut freed) = (runs.len(), 0);
    while left > 0 && !x.is_full() {
        let run = runs[left - 1];
        if slab_contains(rel, &x, root, run.start)? {
            freed = slab_put_run(rel, &mut x, root, run.start, run.nblocks)?;
        } else {
            freed = push_run_in(rel, &mut x, root, run.start, run.nblocks)?;
        }
        if freed < run.nblocks {
            break;
        }
        freed = 0;
        left -= 1;
    }
    if left == runs.len() && freed == 0 {
        return Ok(false);
    }
    x.page_mut(root).seal_root();
    x.finish()?;
    runs.truncate(left);
    if let Some(run) = runs.last_mut() {
        run.start += freed;
        run.nblocks -= freed;
    }
    Ok(true)
}

/// Frees unpublished runs while an error is handled: what fails is left to the orphan sweep.
pub(crate) fn release_unpublished_quiet(rel: &HostRel, runs: &mut Vec<CSiftExtent>) {
    if runs.is_empty() {
        return;
    }
    let _held = hold_interrupts();
    if release_unpublished(rel, runs).is_err() {
        note_orphans(rel);
    }
}

pub unsafe extern "C" fn sift_fsm_release_unpublished(rel: &HostRel, ext: *mut CSiftExtent, n: *mut c_int) {
    // SAFETY: C passes a count and as many runs.
    let (n, ext) = unsafe { (&mut *n, opt_slice_mut(ext, (*n).max(0) as usize)) };
    pg_call_res(rel.as_ptr(), || {
        let mut runs = ext.to_vec();
        let released = release_unpublished(rel, &mut runs);
        ext[..runs.len()].copy_from_slice(&runs);
        *n = runs.len() as c_int;
        released
    });
}

pub unsafe extern "C" fn sift_fsm_release_unpublished_blocks(rel: &HostRel, blocks: *const u32, n: *mut c_int) {
    // SAFETY: C passes a count and as many blocks.
    let (n, blocks) = unsafe { (&mut *n, opt_slice(blocks, (*n).max(0) as usize)) };
    pg_call_res(rel.as_ptr(), || {
        let mut runs = single_blocks(blocks);
        let released = release_unpublished(rel, &mut runs);
        *n = runs.len() as c_int;
        released
    });
}

pub unsafe extern "C" fn sift_fsm_release_unpublished_blocks_quiet(
    rel: Option<&HostRel>,
    blocks: *const u32,
    n: *mut c_int,
) {
    // SAFETY: C passes a count and as many blocks, or null pointers.
    let (Some(rel), Some(n)) = (rel, unsafe { n.as_mut() }) else {
        return;
    };
    // SAFETY: as above.
    let mut runs = single_blocks(unsafe { opt_slice(blocks, (*n).max(0) as usize) });
    release_unpublished_quiet(rel, &mut runs);
    *n = runs.len() as c_int;
}

/// Frees the pages of pools that other relations pushed out. Returns whether there were any.
fn meta_pool_reclaim_retired(rel: &HostRel) -> Result<bool, SiftError> {
    let mut pages = [0; SIFT_FSM_POOL_SPAN as usize];
    let mut recovered = false;
    while let Some(retired) = lease::drain_retired(rel, &mut pages)? {
        if !retired.is_empty() {
            track_alloc(rel)?;
        }
        free_meta_batch(rel, retired)?;
        recovered = true;
    }
    Ok(recovered)
}

fn meta_pool_pages(rel: &HostRel, pool_lost: bool) -> Result<Vec<u32>, SiftError> {
    let recovered = pool_lost && meta_pool_reclaim_retired(rel)?;
    if recovered {
        lease::recovered();
    }
    if let Some(pages) = alloc_meta_batch(rel, pool_lost && !recovered)? {
        return Ok(pages);
    }
    note_orphans(rel);
    sift_f2_pg_maint_request(rel, sift_f2_pg_rel_is_derived(rel))?;
    Ok(Vec::new())
}

fn meta_pool_refill(rel: &HostRel) -> Result<bool, SiftError> {
    if !meta_pool_should_refill(locator(rel), META_POOL_RETRY_EVERY) {
        return Ok(false);
    }
    let Some(pool_lost) = lease::claim(rel)? else {
        return Ok(false);
    };
    let pages = meta_pool_pages(rel, pool_lost);
    let kept = lease::fill(pages.as_deref().unwrap_or_default());
    free_meta_batch(rel, &pages?[kept..])?;
    meta_pool_set_dry(locator(rel), kept == 0);
    Ok(kept > 0)
}

pub fn meta_pool_drain(rel: &HostRel) -> Result<(), SiftError> {
    let mut pages = [0; SIFT_FSM_POOL_SPAN as usize];
    let held = lease::drain(rel, &mut pages)?;
    if !held.is_empty() {
        track_alloc(rel)?;
        free_meta_batch(rel, held)?;
    }
    meta_pool_reclaim_retired(rel).map(|_| ())
}

pub unsafe fn sift_fsm_meta_pool_drain(rel: &HostRel) {
    pg_call_res(rel.as_ptr(), || meta_pool_drain(rel));
}

fn meta_page_from_pool(rel: &HostRel) -> Result<Option<u32>, SiftError> {
    if meta_move_active(rel) {
        return Ok(None);
    }
    Ok(match lease::take(rel)? {
        None if meta_pool_refill(rel)? => lease::take(rel)?,
        taken => taken,
    })
}

/// Takes a metadata page.
pub(crate) fn alloc_meta_page_top(rel: &HostRel) -> Result<u32, SiftError> {
    track_alloc(rel)?;
    if let Some(blk) = meta_page_from_pool(rel)? {
        return Ok(blk);
    }
    let (blk, grew) = alloc_meta_page(&mut FsmCtx::open_shared(rel)?)?;
    if grew {
        meta_pool_set_dry(locator(rel), false);
    }
    Ok(blk)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_alloc_meta_page(rel: &HostRel) -> u32 {
    pg_call_res(rel.as_ptr(), || alloc_meta_page_top(rel))
}

/// Makes room for the release of `n` structure pages.
pub(crate) fn prepare_struct_release(rel: &HostRel, n: u32) -> Result<(), SiftError> {
    if struct_release_room(rel, n, true)? {
        return Ok(());
    }
    let mut c = FsmCtx::open(rel)?;
    if peek_root(rel)?.struct_blocks + u64::from(n) > u64::from(SIFT_FSM_POOL_SPAN) {
        reclaim_struct_batch(&mut c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES)?;
    }
    if n as usize <= SIFT_FSM_PAGE_CAP {
        prepare_struct_tail(&mut c, n)?;
    }
    Ok(())
}

/// Makes room for the release of `n` extents.
pub(crate) fn prepare_release(rel: &HostRel, n: u32) -> Result<(), SiftError> {
    if release_room(rel, n)? { Ok(()) } else { queue_new_head(&mut FsmCtx::open_shared(rel)?) }
}

/// Makes room for a release and returns the locked metapage, which keeps the room free.
pub(crate) fn reserve_release(rel: &HostRel, n: u32, nstruct: u32) -> Result<PgBuf, SiftError> {
    let mut c = FsmCtx::open(rel)?;
    if nstruct > 0 {
        prepare_struct_tail(&mut c, nstruct)?;
    }
    if n > 0 && !release_room(rel, n)? {
        queue_new_head(&mut c)?;
    }
    c.into_meta()
}

/// Releases extents that readers up to `safexid` may still use.
pub fn release(rel: &HostRel, extents: &[CSiftExtent], safexid: u64) -> Result<(), SiftError> {
    if extents.is_empty() {
        return Ok(());
    }
    let mut c = FsmCtx::open(rel)?;
    for chunk in extents.chunks(SIFT_FSM_QUEUE_CAP) {
        if !release_room(rel, chunk.len() as u32)? {
            queue_new_head(&mut c)?;
        }
        let (mut x, root) = c.change_root()?;
        release_guard(rel, x.page(root), chunk)?;
        release_mvcc_in(rel, &mut x, root, chunk, safexid)?;
        x.finish()?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release(rel: &HostRel, ext: *const CSiftExtent, n: c_int, safexid: u64) {
    // SAFETY: C passes a count and as many extents.
    let extents = unsafe { opt_slice(ext, n.max(0) as usize) };
    pg_call_res(rel.as_ptr(), || release(rel, extents, safexid));
}

/// Frees everything that can be freed, and returns how many blocks.
pub fn reclaim_rel(rel: &HostRel, exclusive: bool, keep_empty: bool) -> Result<u64, SiftError> {
    let mut standby_horizon = 0;
    if exclusive && sift_f2_pg_standby_streams() {
        standby_horizon = sift_f2_pg_standby_safe_horizon(rel)?;
        if !sift_f2_pg_standby_conflicts() && standby_horizon == xact::next_full_xid() {
            standby_horizon = 0;
        }
    }
    let mut c = FsmCtx::unlocked(rel);
    (c.exclusive, c.keep_empty, c.standby_horizon) = (exclusive, keep_empty, standby_horizon);
    let mut c = c.locked()?;
    Ok(reclaim_locked(&mut c, false)?.0)
}

pub unsafe fn sift_fsm_reclaim(rel: &HostRel) -> u64 {
    pg_call_res(rel.as_ptr(), || reclaim_rel(rel, false, false))
}

pub unsafe fn sift_fsm_reclaim_exclusive(rel: &HostRel, keep_empty: bool) -> u64 {
    pg_call_res(rel.as_ptr(), || reclaim_rel(rel, true, keep_empty))
}
