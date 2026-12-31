use crate::f2::consts::SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES;
use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::alloc::grow_meta;
use crate::f2::manifest::fsm::core::{ranges, sift_fsm_class_floor};
use crate::f2::manifest::fsm::rehome_coalesce::coalesce_window;
use crate::f2::manifest::fsm::repack::repack;
use crate::f2::manifest::fsm::rt::{FsmCtx, read_list_page, read_root};
use crate::f2::manifest::fsm::rt_lists::{push_class_in, slab_contains, slab_put, slab_put_run, slab_take};
use crate::f2::manifest::fsm::rt_slab::claim_slab;
use crate::f2::manifest::fsm::rt_struct::{payload_replayed, reclaim_struct_batch};
use crate::f2::manifest::fsm_quarantine::{Forest, quarantine_lag, quarantine_refresh, queue_select};
use crate::f2::manifest::pg_io::{
    pg_call_res, pg_check_interrupts, sift_f2_pg_bridge_fence, sift_f2_pg_horizon, sift_f2_pg_phase_visit,
    sift_f2_pg_struct_epoch_attach, sift_f2_pg_wal_conflict,
};
use crate::f2::manifest::slab_reclaim_api::{reclaim_online_slabs, recycle_and_trim_slabs, recycle_slabs_batch};
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::ops::{
    append_mvcc_release_in_buf, apply_promoted_to_root, compact_queue_page_buf, fits_bounded_repack, fsm_xid_matured,
};
use sift_f2_fsm::repack::{
    RepackMode, coalesce_lists_should_repack, eval_quarantine_head_eligible, queue_head_has_room,
    root_is_maintenance_idle,
};
use sift_f2_fsm::slab_ops::root_needs_struct_or_recycle;
use sift_f2_fsm::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_QUEUE_CAP, SiftFsmExtent};
use sift_host::SiftError;
const RECLAIM_BATCH_EXTENTS: usize = 512;

/// Notes which transactions readers can still see, when released extents wait for them.
pub(crate) fn set_horizon(c: &mut FsmCtx<'_>) -> Result<(), SiftError> {
    sift_f2_pg_struct_epoch_attach()?;
    let queued = read_root(c.rel, Lock::Share)?.page().meta().quarantine_head != INVALID_BLOCK_NUMBER;
    (c.horizon, c.vacuum_reading, c.standby_lag) = if queued {
        let horizon = sift_f2_pg_horizon(c.rel)?;
        (horizon.oldest, horizon.vacuum_reading, horizon.standby_lag)
    } else {
        (0, false, 0)
    };
    Ok(())
}

fn matured(c: &FsmCtx<'_>, safexid: u64, lag: u64) -> bool {
    fsm_xid_matured(safexid, c.exclusive, c.standby_horizon, c.vacuum_reading, c.horizon, lag)
}

/// Joins neighbors in the free lists so that an extent of the class `target` can come out.
pub(crate) fn coalesce_lists(c: &mut FsmCtx<'_>, target: usize) -> Result<bool, SiftError> {
    if c.in_reclaim || c.coalesced {
        return Ok(false);
    }
    c.coalesced = true;
    c.make_exclusive()?;
    let small = {
        let root = read_root(c.rel, Lock::Share)?;
        let root = root.page();
        let lag = quarantine_lag(c.rel, root.meta().quarantine_blocks, c.standby_lag)?;
        coalesce_lists_should_repack(root, c.exclusive, c.standby_horizon, c.horizon, lag, c.vacuum_reading)?
    };
    c.in_reclaim = true;
    let changed = if small {
        repack(c, false, RepackMode::Relist)?;
        true
    } else {
        coalesce_window(c, target)?
    };
    c.in_reclaim = false;
    Ok(changed)
}

/// The free list of a released extent, or `None` for pages that return to a metadata slab.
fn release_class(rel: &HostRel, x: &PgXlog<'_>, root: PageSlot, e: &SiftFsmExtent) -> Result<Option<usize>, SiftError> {
    Ok(if slab_contains(rel, x, root, e.start)? { None } else { Some(sift_fsm_class_floor(u64::from(e.nblocks))) })
}

/// Frees up to `limit` matured extents of the queue page that have the class of the one at `first`.
fn promote_entries(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    queue: PageSlot,
    eligible: &[bool],
    first: usize,
    limit: usize,
) -> Result<usize, SiftError> {
    let extents = x.page(queue).extents()?.to_vec();
    let class = release_class(rel, x, root, &extents[first])?;
    let (mut slots, mut pieces) = (Vec::new(), Vec::new());
    for (at, extent) in extents.iter().enumerate().skip(first) {
        if pieces.len() >= limit {
            break;
        }
        if extent.nblocks == 0 || !eligible[at] || release_class(rel, x, root, extent)? != class {
            continue;
        }
        let nblocks = if let Some(class) = class {
            1 << class
        } else {
            slab_put_run(rel, x, root, extent.start, extent.nblocks)?
        };
        if nblocks == 0 {
            break;
        }
        slots.push(at);
        pieces.push(SiftFsmExtent { start: extent.start, nblocks, fence: 0 });
    }
    if let Some(class) = class {
        pieces.truncate(push_class_in(rel, x, root, class, &pieces)?);
    }
    slots.truncate(pieces.len());
    let blocks: Vec<_> = pieces.iter().map(|piece| piece.nblocks).collect();
    let (mut meta, mut v2) = (*x.page(root).meta(), *x.page(root).v2());
    apply_promoted_to_root(&mut meta, &mut v2, x.page_mut(queue).extents_mut()?, &slots, &blocks);
    *x.page_mut(root).meta_mut() = meta;
    *x.page_mut(root).v2_mut() = v2;
    Ok(pieces.len())
}

/// Frees the matured extents of the first queue page. Returns whether there were any.
fn reclaim_head(c: &mut FsmCtx<'_>, head: u32, lag: u64, promoted: &mut usize) -> Result<bool, SiftError> {
    sift_f2_pg_phase_visit(3);
    let rel = c.rel;
    let (before, exclusive) = (*promoted, c.exclusive);
    let page = read_list_page(rel, head, SIFT_FSM_CLASS_QUEUE, Lock::Exclusive)?.page().clone();
    let (mut eligible, conflict) = eval_quarantine_head_eligible(
        &page,
        c.exclusive,
        c.standby_horizon,
        c.horizon,
        lag,
        c.vacuum_reading,
        |start, nblocks, safexid| Ok(sift_f2_pg_bridge_fence(rel, start, nblocks, safexid)? != 0),
    )?;
    eligible.resize(SIFT_FSM_QUEUE_CAP, false);
    loop {
        pg_check_interrupts()?;
        let (mut x, root) = c.change_root()?;
        let queue = x.register(read_list_page(rel, head, SIFT_FSM_CLASS_QUEUE, Lock::Exclusive)?)?;
        let entries = x.page(queue).list().nentries as usize;
        let first = eligible[..entries].iter().position(|&eligible| eligible);
        let Some(first) = first.filter(|_| *promoted != RECLAIM_BATCH_EXTENTS) else {
            if entries == 0 {
                let next = x.page(queue).list().next_blk;
                let m = x.page_mut(root).meta_mut();
                m.quarantine_head = next;
                if m.quarantine_tail == head {
                    m.quarantine_tail = INVALID_BLOCK_NUMBER;
                }
                slab_put(rel, &mut x, root, head)?;
                x.page_mut(root).seal_root();
                x.finish()?;
            }
            return Ok(*promoted > before);
        };
        let n = promote_entries(rel, &mut x, root, queue, &eligible, first, RECLAIM_BATCH_EXTENTS - *promoted)?;
        if n == 0 {
            x.abort();
            claim_slab(c)?;
            continue;
        }
        if *promoted == before && !exclusive {
            sift_f2_pg_wal_conflict(rel, conflict)?;
        }
        *promoted += n;
        sift_f2_pg_phase_visit(1);
        let more = compact_queue_page_buf(x.page_mut(queue), &mut eligible)?;
        if x.page(root).v2().quarantine_min_count == 0 {
            let [root, queue] = x.pages_mut([root, queue])?;
            quarantine_refresh(rel, root, queue)?;
        }
        x.page_mut(root).seal_root();
        x.finish()?;
        if !more {
            return Ok(*promoted > before);
        }
    }
}

/// Frees a batch of matured releases.
pub(crate) fn reclaim_batch(c: &mut FsmCtx<'_>, recycle_empty: bool) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(4);
    if c.in_reclaim || c.reclaimed_batch {
        return Ok(());
    }
    c.in_reclaim = true;
    c.make_exclusive()?;
    c.reclaimed_batch = true;
    let rel = c.rel;
    let mut promoted = 0;
    loop {
        let root = read_root(rel, Lock::Exclusive)?;
        let (m, v2) = (*root.page().meta(), *root.page().v2());
        let (head, oldest) = (m.quarantine_head, v2.quarantine_min_safexid);
        let lag = quarantine_lag(rel, m.quarantine_blocks, c.standby_lag)?;
        // A head page can be empty: a release puts it there before it commits, and a drain can leave it behind.
        let empty = v2.quarantine_min_count == 0 && m.quarantine_extents == 0;
        if head == INVALID_BLOCK_NUMBER || empty || !matured(c, oldest, lag) {
            break;
        }
        let head_lsn = read_list_page(rel, head, SIFT_FSM_CLASS_QUEUE, Lock::Share)?.page().lsn();
        if !payload_replayed(rel, c.meta()?, head_lsn) {
            break;
        }
        drop(root);
        if (promoted == 0 && fits_bounded_repack(&m)) || !queue_select(rel, head, oldest)? {
            repack(c, false, RepackMode::Reclaim)?;
            break;
        }
        if !reclaim_head(c, head, lag, &mut promoted)? || promoted >= RECLAIM_BATCH_EXTENTS {
            break;
        }
    }
    if recycle_empty && !c.keep_empty {
        recycle_slabs_batch(c, RECLAIM_BATCH_EXTENTS as u32, false)?;
    }
    c.in_reclaim = false;
    Ok(())
}

pub fn reclaim_maintenance(rel: &HostRel) -> Result<(), SiftError> {
    let mut c = FsmCtx::unlocked(rel);
    let queue = {
        let root = read_root(rel, Lock::Share)?;
        let root = root.page();
        if root_is_maintenance_idle(root)? {
            return Ok(());
        }
        (!root_needs_struct_or_recycle(root)?).then(|| (*root.meta(), *root.v2()))
    };
    if let Some((m, v2)) = queue {
        set_horizon(&mut c)?;
        let lag = quarantine_lag(rel, m.quarantine_blocks, c.standby_lag)?;
        let empty = v2.quarantine_min_count == 0 && m.quarantine_extents == 0;
        if empty || !matured(&c, v2.quarantine_min_safexid, lag) {
            return Ok(());
        }
    }
    let mut c = c.locked()?;
    reclaim_struct_batch(&mut c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES as u32)?;
    reclaim_batch(&mut c, false)?;
    reclaim_online_slabs(&mut c, RECLAIM_BATCH_EXTENTS as u32).map(|_| ())
}

pub fn sift_fsm_reclaim_maintenance(rel: &HostRel) {
    pg_call_res(rel.as_ptr(), || reclaim_maintenance(rel));
}

/// Frees everything that can be freed. Returns the blocks, and the end of the used ones when `want_hw` asks for it.
pub(crate) fn reclaim_locked(c: &mut FsmCtx<'_>, want_hw: bool) -> Result<(u64, u32), SiftError> {
    let outer = !c.in_reclaim;
    c.make_exclusive()?;
    c.in_reclaim = true;
    let structs = if outer { reclaim_struct_batch(c, u32::MAX)? } else { 0 };
    if want_hw {
        recycle_slabs_batch(c, u32::MAX, true)?;
    }
    let (freed, high_water) = repack(c, want_hw, RepackMode::Reclaim)?;
    if outer && !want_hw {
        recycle_and_trim_slabs(c, u32::MAX)?;
    }
    c.in_reclaim = !outer;
    Ok((structs + freed, high_water))
}

/// Puts an empty page at the head of the release queue. Returns false without a free metadata page.
fn queue_head_record(rel: &HostRel) -> Result<bool, SiftError> {
    sift_f2_pg_phase_visit(5);
    let mut x = PgXlog::start(rel)?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    let Some(blk) = slab_take(rel, &mut x, root)? else {
        return Ok(false);
    };
    let head = x.page(root).meta().quarantine_head;
    let mut forest = Forest::load(rel, head)?;
    let page = x.register_new(PgBuf::new_blk(rel, blk)?)?;
    let page = x.page_mut(page);
    page.init_list(SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, head);
    forest.push(blk, page)?;
    page.seal_list()?;
    let m = x.page_mut(root).meta_mut();
    if head == INVALID_BLOCK_NUMBER {
        m.quarantine_tail = blk;
    }
    m.quarantine_head = blk;
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(true)
}

pub(crate) fn queue_new_head(c: &mut FsmCtx<'_>) -> Result<(), SiftError> {
    pg_check_interrupts()?;
    if queue_head_record(c.rel)? {
        return Ok(());
    }
    grow_meta(c)?;
    if queue_head_record(c.rel)? {
        return Ok(());
    }
    Err(SiftError::corrupt_index("The allocator could not prepend a quarantine page after growing its reserve."))
}

/// Queues released extents until no reader sees them any more.
pub(crate) fn release_mvcc_in(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    extents: &[CSiftExtent],
    safexid: u64,
) -> Result<(), SiftError> {
    let no_room = || {
        SiftError::corrupt_index(format!(
            "The queue of released extents has no room for {}: no room was made for them.",
            extents.len()
        ))
    };
    let m = x.page(root).meta();
    let head = m.quarantine_head;
    if head == INVALID_BLOCK_NUMBER {
        if m.quarantine_tail != INVALID_BLOCK_NUMBER {
            return Err(SiftError::corrupt_index("The quarantine has a tail without a head."));
        }
        return Err(no_room());
    }
    let page = read_list_page(rel, head, SIFT_FSM_CLASS_QUEUE, Lock::Exclusive)?;
    if !queue_head_has_room(page.page(), extents.len())? {
        return Err(no_room());
    }
    let page = x.register(page)?;
    sift_f2_pg_phase_visit(1);
    let [root, page] = x.pages_mut([root, page])?;
    append_mvcc_release_in_buf(root, page, &ranges(extents)?, safexid)
}

/// Moves one page of the release queue to the free lists.
#[cfg(feature = "testing")]
pub fn reclaim_one_batch(rel: &HostRel) -> Result<(), SiftError> {
    let mut c = FsmCtx::unlocked(rel);
    set_horizon(&mut c)?;
    reclaim_batch(&mut c.locked()?, true)
}
