//! How writers come to share the slab of a partition, and how they add to it.

use core::sync::atomic::{Ordering, fence};

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::l0_wire::SIFT_L0_FLUSH_RUNNING;
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::{BoundBytes, SiftPartitionEntry};
use sift_host::SiftError;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::storage::l0::ops::href::SIFT_L0_GC_SHARD_HEAPREF;
use crate::f2::storage::l0::ops::pg::calls::{
    L0Event, L0Gate, gate, my_shard, note, oldest_xid, request_settle, request_slab_flush, test_fails,
};
use crate::f2::storage::l0::ops::pg::heads::{NewSlabHead, part_of_key, part_tail};
use crate::f2::storage::l0::ops::pg::pages::SlabPages;
use crate::f2::storage::l0::ops::shard_dir::apply::ShardWriter;
use crate::f2::storage::l0::ops::shard_dir::table::{HotSlab, HotTable};
use crate::f2::storage::l0::ops::shard_dir::{dir_create, dir_promote, dir_totals, new_dir};
use crate::f2::storage::l0::ops::slab_flush::{flush_cold, flush_slab, sift_l0_bounds_empty_known};
use crate::f2::storage::l0::ops::{
    SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_QUEUED, SIFT_L0_GC_APPLIED, SIFT_L0_GC_NO_PAGES,
    SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_WATCHDOG_PAGES,
};
use crate::f2::storage::root::stor::{stor_sift_globals, stor_store_info};
use crate::f2::storage::store::store_open_impl;

/// What the parts of the relation look like. The store that has it stays until the transaction ends.
pub(crate) fn store_spec(rel: &HostRel) -> Result<&CSiftPartSpec, SiftError> {
    let store = store_open_impl(rel.as_ptr())?;
    // SAFETY: the store is open, and stays so while the transaction has the relation open.
    let spec = unsafe { stor_store_info(store, 1).kinds.cast::<CSiftPartSpec>().as_ref() };
    spec.ok_or_else(|| SiftError::invariant("the store of an open relation describes its parts"))
}

/// How many pages a shared slab may have before its flush cannot wait.
pub(crate) fn flush_now_pages() -> u32 {
    if crate::host::sift_maint_here_available() { SIFT_L0_SLAB_ADAPT_MAX_PAGES } else { SIFT_L0_SLAB_WATCHDOG_PAGES }
}

/// Gives the partition a directory, which writers then share. A chain of references becomes its first shard, and other
/// rows are written as a part first. The caller holds the partition.
pub(crate) fn heat(
    slab: &HotSlab,
    rel: &HostRel,
    entry: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    refs: bool,
) -> Result<(), SiftError> {
    let part_id = entry.part_id;
    let (mut entry, mut tail, mut pages) = (*entry, *tail, SlabPages::new(rel, part_id as u32));
    let mut chain = tail.l0_head;
    if chain != INVALID_BLOCK_NUMBER {
        let header = pages.read(chain)?.header;
        if !refs || !header.is_heapref() || header.is_sealed() || header.is_dir() {
            flush_cold(rel, part_id, &entry.key_lo, store_spec(rel)?, chain, None)?;
            chain = INVALID_BLOCK_NUMBER;
            let now = part_of_key(rel, &entry.key_lo)?;
            if now.part_id == part_id {
                (entry, tail) = (now, part_tail(rel, &now)?);
            }
        }
    }
    let oldest = oldest_xid()?;
    let (blk, dir, bounds) = if chain == INVALID_BLOCK_NUMBER {
        // SAFETY: the store of the open relation describes its parts.
        let bounds = unsafe { sift_l0_bounds_empty_known(store_spec(rel)?) };
        let (blk, dir) = dir_create(&mut pages, new_dir(refs), oldest)?;
        (blk, dir, Some(bounds))
    } else {
        let (blk, dir) = dir_promote(&mut pages, chain, oldest)?;
        (blk, dir, None)
    };
    let head = NewSlabHead::new(part_id, &entry.key_lo, blk, dir_totals(&pages, &dir, false)?);
    NewSlabHead { bounds: bounds.as_ref(), ..head }.commit_to(rel, &entry, &tail, &mut false)?;
    slab.want_no_flush();
    slab.install(blk, &dir);
    request_settle(rel, part_id, &entry.key_lo)
}

/// Gives `recs`, batches of rows or with `refs` references, one after the other to the shard of this backend, and says
/// how the last one ended. `applied` counts those that are stored, also when an error follows.
pub(crate) fn write_shard(
    table: HotTable,
    slab: &HotSlab,
    rel: &HostRel,
    range: &PartRange,
    refs: bool,
    dir: u32,
    recs: &[&[u8]],
    applied: &mut usize,
) -> Result<u32, SiftError> {
    let mut pages = SlabPages::new(rel, range.part_id as u32);
    let shard = my_shard() as u16 | if refs { SIFT_L0_GC_SHARD_HEAPREF } else { 0 };
    let mut write = || {
        wait_for_other_writers(&mut pages, shard)?;
        let waits_next = test_fails(c"l0_shard_wait_next");
        let (procno, flush_pages) = (stor_sift_globals().xid as i32, flush_now_pages());
        let mut result = SIFT_L0_GC_APPLIED;
        while let Some(rec) = recs.get(*applied) {
            if waits_next && *applied > 0 {
                gate(L0Gate::HotShard)?;
            }
            let mut writer = ShardWriter { pages: &mut pages, slab, procno, flush_pages, applied: false };
            let submitted = writer.submit(table, shard, dir, rec);
            *applied += usize::from(writer.applied || matches!(submitted, Ok(SIFT_L0_GC_APPLIED)));
            result = submitted?;
            match result {
                SIFT_L0_GC_APPLIED => {}
                SIFT_L0_GC_NO_PAGES => pages.fill_spares()?,
                _ => break,
            }
        }
        pages.release_unused()?;
        if result == SIFT_L0_GC_APPLIED {
            flush_if_wanted(slab, rel, range.part_id, &range.key_lo)?;
        }
        Ok(result)
    };
    write().inspect_err(|_| note_orphans(rel))
}

/// Flushes the slab when it cannot wait, or asks the maintenance for that.
fn flush_if_wanted(slab: &HotSlab, rel: &HostRel, part_id: u64, key_lo: &BoundBytes) -> Result<(), SiftError> {
    let dir = slab.dir_blk();
    fence(Ordering::Acquire);
    let want = slab.flush_wanted();
    if want == SIFT_L0_FLUSH_ASYNC && slab.change_flush(want, SIFT_L0_FLUSH_QUEUED) {
        return request_slab_flush(rel, part_id, key_lo, true);
    }
    if want == SIFT_L0_FLUSH_NOW && dir != INVALID_BLOCK_NUMBER && slab.start_flush() {
        let flushed = flush_slab(rel, part_id, key_lo, store_spec(rel)?, dir);
        if !matches!(flushed, Ok(true)) {
            slab.change_flush(SIFT_L0_FLUSH_RUNNING, SIFT_L0_FLUSH_NOW);
        }
        return flushed.map(drop);
    }
    if want == SIFT_L0_FLUSH_RUNNING {
        note(L0Event::StormDefer);
    }
    Ok(())
}

/// Lets a test have several writers in a shard at the same time.
#[cfg(feature = "testing")]
fn wait_for_other_writers(pages: &mut SlabPages<'_>, shard: u16) -> Result<(), SiftError> {
    use crate::f2::consts::SIFT_L0_GC_SHARD_MASK;
    use crate::f2::storage::l0::ops::pg::calls::wait_for_gathering;

    let (leads, follows) = (test_fails(c"l0_shard_wait_leader"), test_fails(c"l0_shard_wait_follower"));
    if leads {
        pages.fill_spares()?;
    }
    if leads || follows {
        gate(L0Gate::HotShard)?;
    }
    if follows {
        let shard = shard & SIFT_L0_GC_SHARD_MASK as u16;
        wait_for_gathering(pages.rel, pages.part_id, shard, test_fails(c"l0_shard_wait_follower_2"))?;
    }
    Ok(())
}
#[cfg(not(feature = "testing"))]
const fn wait_for_other_writers(_: &mut SlabPages<'_>, _: u16) -> Result<(), SiftError> {
    Ok(())
}
