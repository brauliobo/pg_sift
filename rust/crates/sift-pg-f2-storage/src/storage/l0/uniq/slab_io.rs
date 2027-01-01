//! What a slab got since a filter read it.

use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabPage, SlabWalk, slab_stamp};
use crate::f2::storage::l0::ops::slab::read_slab;
use crate::f2::storage::l0::rows::SlabGranules;
use crate::f2::storage::l0::uniq::{CChainStamp, CL0HeapRef, CL0ShardDirData};
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use sift_abi::HostRel;
use sift_f2_l0::l0_wire::{SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, slab_page_lsn};
use sift_f2_l0::rows::batch::{Pick, batch_tids};
use sift_f2_wire::page::{SiftPageOpaque, page_used};
use sift_host::SiftError;
use sift_pg_base::abi::CSiftPartSpec;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;
use sift_pg_table::rows::{layout_of, new_rows};
use std::rc::Rc;

/// The page at the head of a slab, or of one of the chains that its directory lists.
pub(super) struct ChainHead {
    pub(super) blk: u32,
    pub(super) refs: bool,
    /// Whether the chain runs from its newest page to its oldest, so the head tells when it grows.
    reverse: bool,
    pub(super) sealed: bool,
    pub(super) dir: Option<CL0ShardDirData>,
    stamp: CChainStamp,
}

impl ChainHead {
    pub(super) fn read(index: &HostRel, part_id: u64, blk: u32) -> Result<Self, SiftError> {
        let page = SlabPage::read(index, part_id as u32, blk)?;
        page.check()?;
        let header = &page.header;
        let stamp = CChainStamp {
            lsn: slab_page_lsn(page.bytes()),
            count: u64::from(header.chain_rows),
            pages: u32::from(header.chain_pages),
            ..CChainStamp::default()
        };
        Ok(Self {
            blk,
            refs: page.holds_refs(),
            reverse: header.flags & SIFT_L0_SLAB_REV != 0,
            sealed: header.flags & SIFT_L0_SLAB_SEALED != 0,
            dir: if header.is_dir() { Some(page.directory()?) } else { None },
            stamp,
        })
    }

    /// The head of a chain, which is no directory.
    pub(super) fn of_chain(index: &HostRel, part_id: u64, blk: u32) -> Result<Self, SiftError> {
        let head = Self::read(index, part_id, blk)?;
        if head.dir.is_some() {
            return Err(damaged(part_id, blk, "a directory stands for a chain"));
        }
        Ok(head)
    }
}

fn damaged(part_id: u64, blk: u32, why: &str) -> SiftError {
    corrupt_err(format!("Block {blk}: the slab of partition {} is damaged: {why}.", part_id as u32))
}

/// How far a filter has read a chain.
#[derive(Clone, Copy)]
pub(super) struct SlabSeen {
    blk: u32,
    generation: u64,
    /// The references or batches of the page at `blk`, or the rows of a chain that runs forward.
    count: usize,
    used: usize,
    last: Option<CL0HeapRef>,
    stamp: CChainStamp,
}

impl SlabSeen {
    pub(super) const fn nothing(head: &ChainHead) -> Self {
        Self { blk: head.blk, generation: 0, count: 0, used: 0, last: None, stamp: head.stamp }
    }

    pub(super) fn with_refs(self, generation: u64, refs: &[CL0HeapRef]) -> Self {
        Self { generation, count: refs.len(), last: refs.last().copied(), ..self }
    }

    /// Whether the chain has nothing new. Only the walk of a chain that runs forward can tell.
    pub(super) fn is_at(&self, head: &ChainHead) -> bool {
        self.blk == head.blk && (head.refs || head.reverse) && self.stamp == head.stamp
    }

    /// How many references of a page the filter has, when it stopped on this page.
    pub(super) fn refs_on(&self, blk: u32, generation: u64, refs: &[CL0HeapRef]) -> Option<usize> {
        let same = blk == self.blk && generation == self.generation && refs.len() >= self.count;
        (same && (self.count == 0 || refs.get(self.count - 1) == self.last.as_ref())).then_some(self.count)
    }
}

/// The references of a page and its generation.
pub(super) fn page_refs(page: &SlabPage, part_id: u64) -> Result<(u64, Vec<CL0HeapRef>), SiftError> {
    page.check()?;
    if !page.holds_refs() {
        return Err(damaged(part_id, page.blk, "a chain of references has a page of rows"));
    }
    Ok((SiftPageOpaque::decode(page.bytes()).generation, page.refs()?.collect()))
}

pub(super) struct Added {
    pub(super) tids: Vec<u64>,
    /// Whether the chain still has all that the filter read of it.
    pub(super) continues: bool,
    pub(super) seen: SlabSeen,
}

fn spec(index: &HostRel) -> Result<&CSiftPartSpec, SiftError> {
    // SAFETY: the index is open. Its description stays in the cache as long as it is.
    let rel = unsafe { guard(|| sift_f2_rel(index.as_ptr()))?.as_ref() };
    rel.map(|rel| &rel.spec).ok_or_else(|| SiftError::invariant("an index has no description"))
}

/// The rows that the batches of a chain got, or `None` when there are none.
pub(super) fn added_rows(
    index: &HostRel,
    part_id: u64,
    head: &ChainHead,
    before: Option<SlabSeen>,
) -> Result<Option<Added>, SiftError> {
    let spec = spec(index)?;
    if head.reverse {
        newer_batches(index, part_id, head, before, spec)
    } else {
        later_rows(index, part_id, head, before, spec)
    }
}

fn newer_batches(
    index: &HostRel,
    part_id: u64,
    head: &ChainHead,
    before: Option<SlabSeen>,
    spec: &CSiftPartSpec,
) -> Result<Option<Added>, SiftError> {
    let layout = Rc::new(layout_of(spec));
    let (mut granules, mut added) = (SlabGranules::new(&layout), Vec::new());
    let mut seen = SlabSeen::nothing(head);
    let mut continues = false;
    for page in SlabWalk::new(index, part_id as u32, head.blk) {
        let page = page?;
        page.check()?;
        let (generation, used) = (SiftPageOpaque::decode(page.bytes()).generation, page_used(page.bytes()));
        let count = usize::from(page.header.nbatches);
        if page.blk == head.blk {
            seen = SlabSeen { generation, count, used, ..seen };
        }
        let known = before.filter(|old| {
            page.blk == old.blk && generation == old.generation && count >= old.count && used >= old.used
        });
        for batch in page.batches()?.skip(known.map_or(0, |old| old.count)) {
            added.extend(batch_tids(batch?, &layout, &mut granules)?);
        }
        if known.is_some() {
            continues = true;
            break;
        }
    }
    Ok(Some(Added { tids: added, continues, seen }))
}

fn later_rows(
    index: &HostRel,
    part_id: u64,
    head: &ChainHead,
    before: Option<SlabSeen>,
    spec: &CSiftPartSpec,
) -> Result<Option<Added>, SiftError> {
    let stamp = slab_stamp(index, part_id as u32, head.blk)?;
    let known = before.filter(|old| old.blk == head.blk);
    let same =
        |old: SlabSeen| (old.stamp.lsn, old.stamp.count, old.stamp.pages) == (stamp.lsn, stamp.count, stamp.pages);
    if known.is_some_and(same) {
        return Ok(None);
    }
    let (no_col, mut rows) = (vec![false; spec.ncols.max(0) as usize], new_rows(spec)?);
    let pick = Pick { tid: None, cols: Some(&no_col) };
    // SAFETY: a transaction reads the slab, with its snapshot when it has one.
    unsafe {
        let snapshot = if pg::ActiveSnapshotSet() { pg::GetActiveSnapshot() } else { core::ptr::null_mut() };
        read_slab(
            index,
            part_id,
            head.blk,
            spec,
            snapshot.cast::<sift_abi::HostSnap>().as_ref(),
            &pick,
            Some(&mut rows),
        )?;
    }
    let from = known.map(|old| old.count).filter(|&count| count <= rows.len());
    let seen = SlabSeen { count: rows.len(), stamp, ..SlabSeen::nothing(head) };
    Ok(Some(Added { tids: rows.tids()[from.unwrap_or(0)..].to_vec(), continues: from.is_some(), seen }))
}
