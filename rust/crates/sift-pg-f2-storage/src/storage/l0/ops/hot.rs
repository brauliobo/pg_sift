//! The locks of a partition, and whether its writers share a slab.

use core::sync::atomic::{Ordering, fence};

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::pg::{HeldHeavyLock, LockMode, PartLock};

use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::mf::rt_read::route_check_inner;
use crate::f2::storage::l0::ops::pg::calls::part_is_hot;
use crate::f2::storage::l0::ops::pg::heads::part_tail;
use crate::f2::storage::l0::ops::pg::l0_hot::{heat, write_shard};
use crate::f2::storage::l0::ops::pg::pages::SlabPages;
use crate::f2::storage::l0::ops::shard_dir::table::HotTable;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabPage;
use crate::f2::storage::l0::ops::slab_flush::widen_bounds;
use crate::f2::storage::l0::ops::{
    CL0Bounds, SIFT_L0_GC_STALE, SIFT_L0_HOT_MOVED, SIFT_L0_NOT_HOT, SIFT_L0_OTHER_KIND,
};

/// Whether somebody else has the partition.
pub(crate) fn is_busy(rel: &HostRel, part_id: u64) -> Result<bool, SiftError> {
    Ok(PartLock::Change.of(rel, part_id).try_hold(LockMode::EXCLUSIVE)?.is_none())
}

/// Locks the partition, or `None` when it no longer has this range.
pub fn lock_range(rel: &HostRel, range: &PartRange) -> Result<Option<(HeldHeavyLock, SiftPartitionEntry)>, SiftError> {
    let lock = PartLock::Change.of(rel, range.part_id).hold(LockMode::EXCLUSIVE)?;
    Ok(route(rel, range)?.map(|entry| (lock, entry)))
}

/// The partition as it is now, or `None` when it no longer has this range.
pub(crate) fn route(rel: &HostRel, range: &PartRange) -> Result<Option<SiftPartitionEntry>, SiftError> {
    let (entry, same) = route_check_inner(rel, range.part_id, &range.key_lo, Some(&range.key_hi))?;
    Ok(same.then_some(entry))
}

/// How writers find the slab of a partition.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sharing {
    /// One after the other.
    Cold,
    /// They share it.
    Hot,
    /// They have to share it, and there is no place in the table for that.
    Refused,
}

/// Lets writers share the slab of a partition that the caller holds, when it is `busy` often enough.
pub(crate) fn settle(rel: &HostRel, entry: &SiftPartitionEntry, refs: bool, busy: bool) -> Result<Sharing, SiftError> {
    let Some(table) = HotTable::get()? else {
        return Ok(Sharing::Cold);
    };
    let (part_id, tail) = (entry.part_id, part_tail(rel, entry)?);
    let mut dir = None;
    if tail.l0_head != INVALID_BLOCK_NUMBER {
        let page = SlabPage::read(rel, part_id as u32, tail.l0_head)?;
        dir = page.header.is_dir().then(|| page.directory()).transpose()?;
    }
    let stays_cold = match dir {
        Some(dir) => dir.is_heapref() != refs,
        None => !part_is_hot(rel, part_id, busy)?,
    };
    if stays_cold {
        return Ok(Sharing::Cold);
    }
    let Some(slab) = table.claim(rel, part_id)? else {
        return Ok(if dir.is_some() { Sharing::Refused } else { Sharing::Cold });
    };
    let settled = if dir.is_some() {
        slab.sync(&SlabPages::new(rel, part_id as u32), tail.l0_head)
    } else {
        heat(&slab, rel, entry, &tail, refs)
    };
    settled.inspect_err(|_| note_orphans(rel))?;
    Ok(Sharing::Hot)
}

pub(crate) fn is_hot(rel: &HostRel, part_id: u64) -> Result<bool, SiftError> {
    let Some(table) = HotTable::get()? else {
        return Ok(false);
    };
    Ok(table.find(rel, part_id)?.is_some_and(|slab| slab.is_open()))
}

/// Gives `recs`, batches of rows or with `refs` references, to the shard of this backend when the partition is hot, and
/// says how that ended. `applied` counts those that are stored, also when an error follows.
pub(crate) fn hot_write(
    rel: &HostRel,
    range: &PartRange,
    refs: bool,
    bounds: Option<&CL0Bounds>,
    recs: &[&[u8]],
    applied: &mut usize,
) -> Result<u32, SiftError> {
    let Some(table) = HotTable::get()? else {
        return Ok(SIFT_L0_NOT_HOT);
    };
    let Some(slab) = table.find(rel, range.part_id)? else {
        return Ok(SIFT_L0_NOT_HOT);
    };
    let dir = slab.dir_blk();
    fence(Ordering::Acquire);
    if dir == INVALID_BLOCK_NUMBER {
        return Ok(SIFT_L0_NOT_HOT);
    }
    if slab.holds_refs() != refs {
        return Ok(SIFT_L0_OTHER_KIND);
    }
    if route(rel, range)?.is_none() {
        return Ok(SIFT_L0_HOT_MOVED);
    }
    if let Some(bounds) = bounds
        && !widen_bounds(rel, range, dir, bounds)?
    {
        return Ok(SIFT_L0_GC_STALE);
    }
    write_shard(table, &slab, rel, range, refs, dir, recs, applied)
}

#[cfg(feature = "testing")]
pub mod testing {
    //! What tests ask of the table of hot partitions.

    use sift_f2_l0::staged::PartRange;

    use super::{HostRel, HotTable, INVALID_BLOCK_NUMBER, Sharing, SiftError, SlabPage, lock_range, settle};
    use crate::f2::storage::l0::ops::SIFT_COMB_HOT_STREAK;
    use crate::f2::storage::l0::ops::pg::calls::exit_holding_slab;

    /// Ends the backend while it holds the entry of the partition.
    pub fn exit_holding(rel: &HostRel, part_id: u64) -> Result<(), SiftError> {
        let held = HotTable::get()?.map(|table| table.claim(rel, part_id)).transpose()?.flatten();
        if held.is_none() {
            return Err(SiftError::invalid(format!("sift: no entry of the hot partitions for partition {part_id}")));
        }
        exit_holding_slab(part_id)
    }

    /// The directory that drains behind the one at `anchor`.
    pub fn draining_dir(rel: &HostRel, part_id: u64, anchor: u32) -> Result<u32, SiftError> {
        if anchor == INVALID_BLOCK_NUMBER {
            return Ok(anchor);
        }
        Ok(SlabPage::read(rel, part_id as u32, anchor)?.directory()?.draining_slab_blk)
    }

    /// Makes the partition hot, as writers do who often wait for each other. Returns whether it is.
    pub fn promote(rel: &HostRel, range: &PartRange, refs: bool) -> Result<bool, SiftError> {
        let Some((_lock, entry)) = lock_range(rel, range)? else {
            return Ok(false);
        };
        for _ in 0..SIFT_COMB_HOT_STREAK {
            if settle(rel, &entry, refs, true)? == Sharing::Hot {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How many others hold the entry of the partition.
    pub fn holders(rel: &HostRel, part_id: u64) -> Result<u32, SiftError> {
        let held = HotTable::get()?.map(|table| table.find(rel, part_id)).transpose()?.flatten();
        Ok(held.map_or(0, |slab| slab.holders().saturating_sub(1)))
    }
}
